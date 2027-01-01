//! Captures what goes to the default output device with WASAPI loopback and converts it to 44100 Hz stereo 16-bit.
//! No driver needed. Restarts itself when the device changes or disappears.

use crate::audio::devices::{self, Com, Player, Recorder};
use crate::audio::resampler::SincResampler;
use crate::protocol::clock::{PreciseTimer, ProAudio};
use crate::protocol::session::{Logger, PcmSource, SAMPLE_RATE};
use crate::sync::{Cancel, lock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;
use windows::core::{PCWSTR, Result, implement};

const RING_FRAMES: u64 = SAMPLE_RATE as u64;
const TARGET_FRAMES: u64 = 1323; // 30 ms: covers capture (10 ms) and send (8 ms) jitter
const MAX_FRAMES: u64 = 8820; // anything above 200 ms (sleep, dropouts) is discarded
const EXCESS_FRAMES: u64 = 1764; // also discarded when the average stays 40 ms above target
const MAX_RATE_TRIM: f64 = 0.003; // at most ±0.3%; the pitch change is inaudible
const TRIM_PER_FRAME: f64 = 2.5e-6;

/// Single-producer, single-consumer ring of stereo frames. `written` is only changed by the capture thread and `read`
/// only by the consumer; each frame is one atomic, so a lapped reader gets wrong audio but never a torn value.
struct Ring {
    frames: Box<[AtomicU32]>,
    written: AtomicU64,
    read: AtomicU64,
    skip_backlog: AtomicBool,
    priming: AtomicBool,
    underruns: AtomicU64,
    skips: AtomicU64,
}

impl Ring {
    fn new() -> Ring {
        Ring {
            frames: (0..RING_FRAMES).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            read: AtomicU64::new(0),
            skip_backlog: AtomicBool::new(false),
            priming: AtomicBool::new(true),
            underruns: AtomicU64::new(0),
            skips: AtomicU64::new(0),
        }
    }

    fn fill(&self) -> u64 {
        self.written.load(Ordering::Acquire) - self.read.load(Ordering::Acquire)
    }

    fn push(&self, left: i16, right: i16) {
        let written = self.written.load(Ordering::Relaxed);
        // If the consumer has stalled, dropping old samples keeps latency bounded. `read` belongs to the consumer, so
        // here we only ask for the skip.
        if written - self.read.load(Ordering::Acquire) >= MAX_FRAMES {
            self.skip_backlog.store(true, Ordering::Release);
        }
        let frame = (left as u16 as u32) << 16 | right as u16 as u32;
        self.frames[(written % RING_FRAMES) as usize].store(frame, Ordering::Relaxed);
        self.written.store(written + 1, Ordering::Release);
    }

    fn pop(&self, interleaved: &mut [i16]) {
        let wanted = interleaved.len() as u64 / 2;
        let mut read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Acquire);
        if self.skip_backlog.swap(false, Ordering::AcqRel) && written > read + TARGET_FRAMES {
            // While priming, silence is playing: nobody hears a jump.
            if !self.priming.load(Ordering::Relaxed) {
                self.skips.fetch_add(1, Ordering::Relaxed);
            }
            read = written - TARGET_FRAMES;
        }
        let available = written - read;
        let ready = if self.priming.load(Ordering::Relaxed) {
            available >= TARGET_FRAMES.max(wanted)
        } else if available < wanted {
            // On underrun, play silence until the target fill is back instead of stuttering through small fragments.
            self.underruns.fetch_add(1, Ordering::Relaxed);
            false
        } else {
            true
        };
        self.priming.store(!ready, Ordering::Relaxed);
        if ready {
            for (i, out) in interleaved.as_chunks_mut().0.iter_mut().enumerate() {
                let frame = self.frames[((read + i as u64) % RING_FRAMES) as usize].load(Ordering::Relaxed);
                *out = [(frame >> 16) as i16, frame as i16];
            }
            read += wanted;
        } else {
            interleaved.fill(0);
        }
        self.read.store(read, Ordering::Release);
    }
}

type DeviceCallback = Box<dyn Fn(String) + Send>;

struct Shared {
    ring: Ring,
    peak: AtomicU32,
    stop: Cancel,
    device_changed: Arc<AtomicBool>,
    log: Logger,
}

pub struct LoopbackSource {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl LoopbackSource {
    /// `device_active` is called with the device ID whenever the captured device changes.
    pub fn start(log: Logger, device_active: impl Fn(String) + Send + 'static) -> LoopbackSource {
        let shared = Arc::new(Shared {
            ring: Ring::new(),
            peak: AtomicU32::new(0),
            stop: Cancel::default(),
            device_changed: Arc::default(),
            log,
        });
        let (worker, callback): (_, DeviceCallback) = (shared.clone(), Box::new(device_active));
        let thread =
            thread::Builder::new().name("Audio capture".into()).spawn(move || worker.capture_loop(&callback)).ok();
        LoopbackSource { shared, thread: Mutex::new(thread) }
    }

    pub fn underruns(&self) -> u64 {
        self.shared.ring.underruns.load(Ordering::Relaxed)
    }

    /// Times buffered audio was dropped to keep the latency bounded; each one is a small audible jump.
    pub fn skips(&self) -> u64 {
        self.shared.ring.skips.load(Ordering::Relaxed)
    }

    pub fn buffered_ms(&self) -> u64 {
        self.shared.ring.fill() * 1000 / SAMPLE_RATE as u64
    }

    /// Drops what was captured while nothing was streaming. Only between streams: the ring has one consumer.
    pub fn start_fresh(&self) {
        self.shared.ring.priming.store(true, Ordering::Relaxed);
        self.shared.ring.skip_backlog.store(true, Ordering::Release);
    }

    /// Peak level over the last 100 ms (0..1), for diagnostics.
    pub fn peak(&self) -> f32 {
        f32::from_bits(self.shared.peak.load(Ordering::Relaxed))
    }

    pub fn stop(&self) {
        self.shared.stop.cancel();
        if let Some(thread) = lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}

impl Drop for LoopbackSource {
    fn drop(&mut self) {
        self.stop();
    }
}

impl PcmSource for LoopbackSource {
    fn read(&self, interleaved: &mut [i16]) {
        self.shared.ring.pop(interleaved);
    }
}

#[implement(IMMNotificationClient)]
struct EndpointWatcher(Arc<AtomicBool>);

#[allow(non_snake_case)]
impl IMMNotificationClient_Impl for EndpointWatcher_Impl {
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _id: &PCWSTR) -> Result<()> {
        if flow == eRender && role == eMultimedia {
            self.0.store(true, Ordering::Release);
        }
        Ok(())
    }
    fn OnDeviceStateChanged(&self, _id: &PCWSTR, _state: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _id: &PCWSTR, _key: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

impl Shared {
    fn capture_loop(&self, device_active: &DeviceCallback) {
        let _com = Com::multithreaded();
        let _pro_audio = ProAudio::enter();
        let mut last_error = String::new();
        while !self.stop.is_cancelled() {
            let result = devices::enumerator().and_then(|enumerator| {
                let watcher: IMMNotificationClient = EndpointWatcher(self.device_changed.clone()).into();
                unsafe { enumerator.RegisterEndpointNotificationCallback(&watcher)? };
                let result = self.capture_until_error(&enumerator, device_active, &mut last_error);
                let _ = unsafe { enumerator.UnregisterEndpointNotificationCallback(&watcher) };
                result
            });
            if let Err(e) = result {
                // Repeats of the same error (no output device, for example) are logged once.
                let message = e.to_string();
                if message != last_error {
                    (self.log)(&format!("Restarting capture: {message}"));
                }
                last_error = message;
                self.stop.wait(Duration::from_millis(500));
            }
        }
    }

    fn capture_until_error(
        &self,
        enumerator: &IMMDeviceEnumerator,
        device_active: &DeviceCallback,
        last_error: &mut String,
    ) -> Result<()> {
        while !self.stop.is_cancelled() {
            self.device_changed.store(false, Ordering::Release);
            self.capture_from(&devices::default_device(enumerator, eRender)?, device_active)?;
            last_error.clear();
        }
        Ok(())
    }

    /// Runs until stopped or the default device changes.
    fn capture_from(&self, device: &IMMDevice, device_active: &DeviceCallback) -> Result<()> {
        let recorder = Recorder::start(device, true, 20)?;
        // When no app is playing, loopback produces no data and the timeline starves. Writing silence to the device
        // keeps the capture running continuously.
        let keep_alive = Player::start(device, 200)?;

        let rate = recorder.rate;
        let mut resampler = SincResampler::new(rate as f64, SAMPLE_RATE as f64);
        let nominal_step = rate as f64 / SAMPLE_RATE as f64;
        let mut dither = Dither(0x9E37_79B9);
        let mut smoothed_fill = TARGET_FRAMES as f64;
        let (mut peak, mut peak_frames) = (0f32, 0);
        let mut block = Vec::new();
        let timer = PreciseTimer::new();

        (self.log)(&format!(
            "Capturing: {}, {rate} Hz, {} channels",
            devices::friendly_name(device),
            recorder.channels
        ));
        device_active(devices::device_id(device)?);

        let mut ticks = 0u32;
        while !self.stop.is_cancelled() && !self.device_changed.load(Ordering::Acquire) {
            while recorder.read(&mut block)? {
                for frame in block.chunks_exact(recorder.channels) {
                    let (left, right) = downmix(frame);
                    resampler.push(left, right);
                    peak = peak.max(left.abs()).max(right.abs());
                }
                peak_frames += block.len() / recorder.channels;
                if peak_frames >= rate as usize / 10 {
                    self.peak.store(peak.to_bits(), Ordering::Relaxed);
                    (peak, peak_frames) = (0.0, 0);
                }

                smoothed_fill += (self.ring.fill() as f64 - smoothed_fill) * 0.02;
                if smoothed_fill > (TARGET_FRAMES + EXCESS_FRAMES) as f64 {
                    // Rate trimming would take tens of seconds to drain this backlog; skip it instead of carrying the
                    // extra latency.
                    self.ring.skip_backlog.store(true, Ordering::Release);
                    smoothed_fill = TARGET_FRAMES as f64;
                }
                let trim =
                    ((smoothed_fill - TARGET_FRAMES as f64) * TRIM_PER_FRAME).clamp(-MAX_RATE_TRIM, MAX_RATE_TRIM);
                resampler.pull(nominal_step * (1.0 + trim), |l, r| self.ring.push(dither.pcm(l), dither.pcm(r)));
            }
            ticks = ticks.wrapping_add(1);
            if ticks % 16 == 0 {
                keep_alive.fill_silence()?;
            }
            timer.wait(Duration::from_millis(2));
        }
        Ok(())
    }
}

fn downmix(s: &[f32]) -> (f32, f32) {
    const CENTER: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match s {
        [mono] => (*mono, *mono),
        [left, right] | [left, right, _] => (*left, *right),
        // Order is FL FR C LFE (B/S L R ...). LFE is dropped and gain is lowered to avoid clipping.
        _ => {
            let extra = |from: usize, needed: usize| if s.len() >= needed { s[from] * CENTER } else { 0.0 };
            let center = s[2] * CENTER;
            ((s[0] + center + extra(4, 6) + extra(6, 8)) * 0.5, (s[1] + center + extra(5, 6) + extra(7, 8)) * 0.5)
        }
    }
}

/// TPDF dither when reducing to 16 bits; no noise is added to digital silence.
struct Dither(u32);

impl Dither {
    fn pcm(&mut self, sample: f32) -> i16 {
        if sample == 0.0 {
            return 0;
        }
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        let (a, b) = ((self.0 & 0xFFFF) as f32 / 65536.0, (self.0 >> 16) as f32 / 65536.0);
        (sample * 32767.0 + a - b).round() as i16 // saturates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(ring: &Ring, from: u64, count: u64) {
        (from..from + count).for_each(|i| ring.push(i as i16, -(i as i16)));
    }

    #[test]
    fn ring_primes_underruns_and_recovers() {
        let ring = Ring::new();
        let mut out = [1i16; 704];
        push(&ring, 0, 1000);
        ring.pop(&mut out);
        assert!(out.iter().all(|&s| s == 0), "silence until 30 ms are buffered");
        push(&ring, 1000, 400);
        for packet in 0..3 {
            ring.pop(&mut out);
            assert_eq!((out[0], out[1]), (packet * 352, -packet * 352));
        }
        ring.pop(&mut out);
        assert_eq!((out[0], ring.underruns.load(Ordering::Relaxed)), (0, 1));
        push(&ring, 1400, 1323);
        ring.pop(&mut out);
        assert_eq!(out[0], 1056, "nothing is lost by an underrun");
    }

    #[test]
    fn ring_skips_a_backlog() {
        let ring = Ring::new();
        let mut out = [0i16; 704];
        push(&ring, 0, 10_000);
        ring.pop(&mut out);
        let state = |out: &[i16]| (out[0], ring.skips.load(Ordering::Relaxed));
        assert_eq!(state(&out), ((10_000 - TARGET_FRAMES) as i16, 0), "before the stream starts, a skip is not heard");
        push(&ring, 10_000, 10_000);
        ring.pop(&mut out);
        assert_eq!(state(&out), ((20_000 - TARGET_FRAMES) as i16, 1));
    }

    #[test]
    fn surround_downmix() {
        assert_eq!(downmix(&[0.5]), (0.5, 0.5));
        assert_eq!(downmix(&[0.1, 0.2]), (0.1, 0.2));
        let (left, right) = downmix(&[1.0, 0.0, 0.0, 1.0, 0.0, 1.0]);
        assert_eq!((left, right), (0.5, std::f32::consts::FRAC_1_SQRT_2 * 0.5));
    }
}
