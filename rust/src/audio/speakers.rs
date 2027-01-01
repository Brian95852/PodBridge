//! Makes HomePods appear as speakers in Windows, through the driver of Synchronous Audio Router (see `driver.rs`).
//!
//! Each speaker is one open handle to the driver; it disappears when the handle is closed, also if PodBridge crashes.
//! The driver has no clock of its own: a thread per speaker moves the play position on in real time. The sound itself is
//! captured with loopback like that of any other output. The driver's interface is documented in its
//! driver/docs/behavior.md.

use crate::driver;
use crate::log;
use crate::protocol::clock::{PreciseTimer, ProAudio};
use crate::sync::Cancel;
use crate::win::copy_wide;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE};
use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::SetEvent;
use windows::core::Result;

const SET_BUFFER_LAYOUT: u32 = 0x22C007;
const CREATE_ENDPOINT: u32 = 0x22C00B;
const TAKE_EVENTS: u32 = 0x22C00C;

/// What AirPlay plays, so nothing has to be resampled after Windows has mixed it.
const SAMPLE_RATE: u32 = 44_100;
const SAMPLE_BYTES: u32 = 2;
const CHANNELS: u32 = 2;
/// 3.3 ms, a third of the 10 ms steps Windows mixes in.
const PERIOD_FRAMES: u32 = 147;
const PERIOD: Duration = Duration::from_nanos(1_000_000_000 * PERIOD_FRAMES as u64 / SAMPLE_RATE as u64);
/// After a longer gap, such as sleep, the clock starts anew instead of catching up.
const MAX_LAG: Duration = Duration::from_millis(200);

#[repr(C)]
struct LayoutRequest {
    buffer_size: u32,
    period_bytes: u32,
    sample_rate: u32,
    sample_bytes: u32,
    minimum_periods: u32,
}

#[repr(C)]
#[derive(Default)]
struct Layout {
    address: u64,
    size: u32,
    registers: u32,
}

#[repr(C)]
struct EndpointRequest {
    kind: u32,
    index: u32,
    channels: u32,
    id: [u16; 64],
    name: [u16; 64],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EventRecord {
    handle: u64,
    generation: u32,
    index: u32,
}

/// Shared with the driver and with every program that plays; nothing in it can be trusted.
#[repr(C)]
struct Registers {
    /// Lowest bit: playing. The others change with every new stream.
    generation: AtomicU32,
    position: AtomicU32,
    _reserved: u32,
    _buffer_offset: u32,
    buffer_size: AtomicU32,
    notifications: AtomicU32,
    channels: AtomicU32,
}

/// The ID a HomePod's speaker has in the driver, which Windows reports back as a property of the output.
/// Windows keeps the first name it has seen for an ID, so a renamed HomePod gets a new one.
pub fn speaker_id(pod: &str, name: &str) -> String {
    // Hashed: the driver allows 63 characters and no slashes.
    let hash = Sha256::digest(format!("{pod}\n{name}"));
    hash[..16].iter().fold("PodBridge-".to_owned(), |id, byte| id + &format!("{byte:02x}"))
}

/// A speaker in Windows; gone when dropped.
pub struct Speaker {
    pub pod: String,
    pub name: String,
    stop: Cancel,
    thread: Option<JoinHandle<()>>,
}

impl Speaker {
    pub fn start(pod: String, name: String) -> Speaker {
        let stop = Cancel::default();
        let (id, label, cancel) = (speaker_id(&pod, &name), name.clone(), stop.clone());
        let thread = thread::Builder::new()
            .name("Speaker clock".into())
            .spawn(move || {
                if let Err(e) = run(&id, &label, &cancel) {
                    log!("Could not add {label} to the Windows speakers: {e}");
                }
            })
            .ok();
        Speaker { pod, name, stop, thread }
    }

    /// False if it could not be created.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Control(File);

impl Control {
    fn open() -> Result<Control> {
        let path = driver::control_path()
            .ok_or(windows::core::Error::from_hresult(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult()))?;
        Ok(Control(OpenOptions::new().read(true).write(true).custom_flags(FILE_FLAG_OVERLAPPED.0).open(path)?))
    }

    /// Sends a request and waits for it, or with `wait` off gives up if it cannot be answered at once. Returns the
    /// number of bytes received. `I` and `O` must be laid out as the driver expects for `code`.
    unsafe fn request<I, O>(&self, code: u32, input: &[I], output: &mut [O], wait: bool) -> Result<usize> {
        let handle = HANDLE(self.0.as_raw_handle());
        let (mut pending, mut received) = (OVERLAPPED::default(), 0);
        unsafe {
            let sent = DeviceIoControl(
                handle,
                code,
                Some(input.as_ptr().cast()),
                size_of_val(input) as u32,
                Some(output.as_mut_ptr().cast()),
                size_of_val(output) as u32,
                None,
                Some(&mut pending),
            );
            match sent {
                Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => return Err(e),
                Err(_) if !wait => {
                    let _ = CancelIoEx(handle, Some(&pending));
                }
                _ => {}
            }
            // Windows uses `pending` and `output` until the request is done, so this always waits for the end.
            GetOverlappedResult(handle, &pending, &mut received, true)?;
        }
        Ok(received as usize)
    }
}

fn run(id: &str, name: &str, stop: &Cancel) -> Result<()> {
    let control = Control::open()?;
    let layout = LayoutRequest {
        buffer_size: 1 << 20,
        period_bytes: PERIOD_FRAMES * SAMPLE_BYTES,
        sample_rate: SAMPLE_RATE,
        sample_bytes: SAMPLE_BYTES,
        minimum_periods: 0,
    };
    let mut memory = [Layout::default()];
    unsafe { control.request(SET_BUFFER_LAYOUT, &[layout], &mut memory, true)? };
    let mut endpoint = EndpointRequest { kind: 2, index: 0, channels: CHANNELS, id: [0; 64], name: [0; 64] };
    copy_wide(id, &mut endpoint.id);
    copy_wide(name, &mut endpoint.name);
    unsafe { control.request::<_, u8>(CREATE_ENDPOINT, &[endpoint], &mut [], true)? };
    log!("Added {name} to the Windows speakers");

    // The driver maps this memory into our process for as long as `control` is open.
    let registers = unsafe { &*((memory[0].address as usize + memory[0].registers as usize) as *const Registers) };
    let _pro_audio = ProAudio::enter();
    let timer = PreciseTimer::new();
    let mut event = None;
    let mut next = Instant::now() + PERIOD;
    while !stop.is_cancelled() {
        if registers.generation.load(Ordering::Acquire) & 1 == 0 {
            stop.wait(Duration::from_millis(10));
            next = Instant::now() + PERIOD;
            continue;
        }
        timer.wait(next.saturating_duration_since(Instant::now()));
        let now = Instant::now();
        if now.saturating_duration_since(next) > MAX_LAG {
            next = now;
        }
        while next <= now {
            tick(&control, registers, &mut event);
            next += PERIOD;
        }
    }
    Ok(())
}

/// Moves the play position on by one period and wakes the player when it has to refill its buffer.
fn tick(control: &Control, registers: &Registers, event: &mut Option<(u32, OwnedHandle)>) {
    let generation = registers.generation.load(Ordering::Acquire);
    let notifications = registers.notifications.load(Ordering::Relaxed);
    if notifications > 0 && event.as_ref().is_none_or(|(of, _)| *of >> 1 != generation >> 1) {
        *event = take_events(control).or(event.take());
    }
    let step = registers.channels.load(Ordering::Relaxed).min(CHANNELS) * PERIOD_FRAMES * SAMPLE_BYTES;
    let size = registers.buffer_size.load(Ordering::Relaxed);
    let Some((position, wake)) = advance(registers.position.load(Ordering::Relaxed), size, step, notifications) else {
        return;
    };
    if wake {
        // Without its event the player would miss the refill, so the position waits for it.
        let Some((_, event)) = event.as_ref().filter(|(of, _)| *of >> 1 == generation >> 1) else { return };
        registers.position.store(position, Ordering::Release);
        let _ = unsafe { SetEvent(HANDLE(event.as_raw_handle())) };
    } else {
        registers.position.store(position, Ordering::Release);
    }
}

/// The next position, and whether the player must be woken: at the end of the buffer, with two notifications also in the
/// middle. None if the numbers make no sense.
fn advance(position: u32, size: u32, step: u32, notifications: u32) -> Option<(u32, bool)> {
    if step == 0 || step > size || size > 1 << 20 || position >= size {
        return None;
    }
    let next = (position + step) % size;
    let (was_late, is_late) = (position >= size / 2, next >= size / 2);
    Some((next, notifications >= 1 && was_late && !is_late || notifications >= 2 && !was_late && is_late))
}

/// The event of the newest stream that has registered one.
fn take_events(control: &Control) -> Option<(u32, OwnedHandle)> {
    let mut records = [EventRecord::default(); 32];
    let received = unsafe { control.request::<u8, _>(TAKE_EVENTS, &[], &mut records, false) }.ok()?;
    let count = received / size_of::<EventRecord>();
    // The driver has made these handles for us; they are closed when dropped.
    let own = |r: &EventRecord| (r.generation, unsafe { OwnedHandle::from_raw_handle(r.handle as usize as _) });
    // Every handle is taken over, so that the older ones are closed.
    records[..count].iter().fold(None, |_, record| Some(own(record)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_sizes() {
        let sizes =
            [size_of::<LayoutRequest>(), size_of::<Layout>(), size_of::<EndpointRequest>(), size_of::<Registers>()];
        assert_eq!(sizes, [20, 16, 268, 28]);
        assert_eq!(size_of::<EventRecord>(), 16);
        assert_eq!(speaker_id("AA:BB", "Kitchen").len(), 42);
    }

    #[test]
    fn position_wraps_and_wakes() {
        // Two halves of three periods each, as Windows uses it.
        let (step, size) = (588, 588 * 6);
        let (mut position, mut woken) = (0, Vec::new());
        for i in 1..=12 {
            let (next, wake) = advance(position, size, step, 2).unwrap();
            position = next;
            if wake {
                woken.push(i);
            }
        }
        assert_eq!((position, woken), (0, vec![3, 6, 9, 12]));
        assert_eq!(advance(size - step, size, step, 1), Some((0, true)));
        assert_eq!(advance(size / 2 - step, size, step, 1), Some((size / 2, false)));
        for (position, size, step) in [(0, 0, 588), (0, 100, 588), (size, size, 588), (0, size, 0), (0, u32::MAX, 588)]
        {
            assert_eq!(advance(position, size, step, 2), None);
        }
    }

    /// Needs the driver. Adds a speaker, plays a quiet tone on it and expects to capture the same tone in real time.
    #[test]
    #[ignore]
    fn real_speaker() {
        use crate::audio::devices::{self, Com, Player, Recorder};
        let _com = Com::multithreaded();
        // A new name every time: an earlier one must not stick.
        let name = format!("PodBridge test {}", std::process::id());
        let enumerator = devices::enumerator().unwrap();
        let find = || {
            let wanted = Some(speaker_id("test", &name));
            devices::outputs(&enumerator).unwrap().into_iter().find(|d| devices::speaker_id(d) == wanted)
        };
        let wait_for = |there: bool| {
            let until = Instant::now() + Duration::from_secs(15);
            while find().is_some() != there {
                assert!(Instant::now() < until, "speaker there: {}", !there);
                thread::sleep(Duration::from_millis(50));
            }
        };
        let speaker = Speaker::start("test".into(), name.clone());
        wait_for(true);
        let device = find().unwrap();
        println!("{}", devices::friendly_name(&device));
        assert!(devices::friendly_name(&device).starts_with(&name));
        let recorder = Recorder::start(&device, true, 100).unwrap();
        let player = Player::start(&device, 100).unwrap();
        println!("{} Hz, {} channels", recorder.rate, recorder.channels);
        let (mut phase, mut block, mut heard, mut peak) = (0f32, Vec::new(), 0, 0f32);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            player
                .fill(|| {
                    phase = (phase + 440.0 / player.rate as f32).fract();
                    (phase * std::f32::consts::TAU).sin() * 0.1
                })
                .unwrap();
            while recorder.read(&mut block).unwrap() {
                heard += block.len() / recorder.channels;
                peak = block.iter().fold(peak, |p, s| p.max(s.abs()));
            }
            thread::sleep(Duration::from_millis(5));
        }
        let seconds = heard as f32 / recorder.rate as f32;
        println!("{seconds:.2} s captured in 5 s, peak {peak:.3}");
        assert!((seconds - 5.0).abs() < 0.2 && (peak - 0.1).abs() < 0.01);
        drop((recorder, player));
        drop(speaker);
        wait_for(false);
    }
}
