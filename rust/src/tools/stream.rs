//! --test and --sweep: streaming without the UI.

use super::{SavedVolume, number, option};
use crate::audio::devices;
use crate::audio::loopback::LoopbackSource;
use crate::log;
use crate::protocol::mdns::ChannelMode;
use crate::protocol::session::*;
use crate::sync::lock;
use crate::win::AnyResult;
use std::f64::consts::TAU;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::eRender;

pub fn host(args: &[String]) -> AnyResult<Ipv4Addr> {
    Ok(option(args, "--ip").ok_or("--ip is required")?.parse()?)
}

pub fn open(host: Ipv4Addr, latency_frames: u32, log: Logger) -> Result<Arc<AirPlaySession>, SessionError> {
    let options = SessionOptions {
        client_name: "PodBridge".into(),
        device_id: "AA:BB:CC:11:22:33".into(),
        latency_frames,
        network_priority: true,
        channel: ChannelMode::Stereo,
    };
    AirPlaySession::new(host, 7000, options, log)
}

struct Tone {
    hz: f64,
    phase: Mutex<f64>,
    enabled: AtomicBool,
}

impl PcmSource for Tone {
    fn read(&self, out: &mut [i16]) {
        let on = self.enabled.load(Ordering::Relaxed) && self.hz > 0.0;
        let mut phase = lock(&self.phase);
        for frame in out.as_chunks_mut::<2>().0 {
            frame.fill(if on { (phase.sin() * 6000.0) as i16 } else { 0 });
            *phase = (*phase + TAU * self.hz / SAMPLE_RATE as f64) % TAU;
        }
    }
}

/// PodBridge --test --ip 192.168.1.50 --seconds 40 [--tone 440] [--loopback] [--volume 25] [--latency 22050]
pub fn test(args: &[String]) -> AnyResult<i32> {
    let seconds = number(args, "--seconds", 10)?;
    let started = Instant::now();
    let print: Logger = Arc::new(move |line| println!("{:8.3} {line}", started.elapsed().as_secs_f64()));
    let session = open(host(args)?, number(args, "--latency", 66150)?, print.clone())?;
    let (sender, closed) = mpsc::channel();
    session.on_closed(move |reason, _| {
        let _ = sender.send(reason);
    });
    if let Err(e) = session.connect() {
        print(&format!("CONNECTION FAILED: {e}"));
        session.stop();
        return Ok(2);
    }

    let loopback =
        args.iter().any(|a| a == "--loopback").then(|| Arc::new(LoopbackSource::start(print.clone(), |_| {})));
    let tone =
        Arc::new(Tone { hz: number(args, "--tone", 0.0)?, phase: Mutex::new(0.0), enabled: AtomicBool::new(false) });
    let source: Arc<dyn PcmSource> = match &loopback {
        Some(loopback) => loopback.clone(),
        None => tone.clone(),
    };
    session.start_streaming(Arc::new(PacketFanout::new(source)), Instant::now())?;
    print(&format!("Streaming. Current volume: {:.0}%", session.volume()?.unwrap_or(-1.0)));
    if option(args, "--volume").is_some() {
        session.set_volume(number(args, "--volume", 0.0)?)?;
    }
    sleep(Duration::from_millis(300));
    tone.enabled.store(true, Ordering::Relaxed);

    if let Err(RecvTimeoutError::Timeout) = closed.recv_timeout(Duration::from_secs(seconds)) {
        let (sent, resent) = (session.packets_sent(), session.packets_retransmitted());
        let (underruns, skips) = loopback.as_ref().map_or((0, 0), |l| (l.underruns(), l.skips()));
        print(&format!(
            "Done: {seconds} s, {sent} packets, {resent} retransmits, {underruns} underruns, {skips} skips"
        ));
        session.stop();
        return Ok(0);
    }
    print(&format!("SESSION CLOSED EARLY ({} packets)", session.packets_sent()));
    Ok(3)
}

/// Streams whatever is playing with a series of buffer sizes so the smallest clean one can be found by ear. The short
/// silence between sections makes them easy to count.
/// PodBridge --sweep --ip 192.168.1.50 --values 200,150,120,100,85 --seconds 15
pub fn sweep(args: &[String]) -> AnyResult<i32> {
    let host = host(args)?;
    let seconds: u32 = number(args, "--seconds", 15)?;
    let values = option(args, "--values")
        .unwrap_or("200,150,120,100,85")
        .split(',')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()?;
    let report = |line: String| {
        println!("{line}");
        log!("{line}");
    };

    // Same order as the app: capture starts first, the speakers are muted after.
    let loopback = Arc::new(LoopbackSource::start(Arc::new(log::write), |_| {}));
    sleep(Duration::from_millis(500));
    report(format!("Peak captured before muting: {:.3}", loopback.peak()));
    let speakers = SavedVolume::of(&devices::default_device(&devices::enumerator()?, eRender)?)?;
    speakers.set_mute(true)?;
    for (i, ms) in values.iter().enumerate() {
        let session = open(host, ms * SAMPLE_RATE / 1000, Arc::new(|_| {}))?;
        session.connect()?;
        let underruns_before = loopback.underruns();
        session.start_streaming(Arc::new(PacketFanout::new(loopback.clone())), Instant::now())?;
        if option(args, "--volume").is_some() {
            session.set_volume(number(args, "--volume", 0.0)?)?;
        }
        let volume = session.volume()?.unwrap_or(-1.0);
        let mut loudest = 0f32;
        for _ in 0..seconds * 10 {
            sleep(Duration::from_millis(100));
            loudest = loudest.max(loopback.peak());
        }
        report(format!(
            "Section {}: buffer {ms} ms, HomePod volume {volume:.0}%, captured peak {loudest:.3}, {} packets, {} retransmits, {} underruns",
            i + 1,
            session.packets_sent(),
            session.packets_retransmitted(),
            loopback.underruns() - underruns_before
        ));
        session.stop();
        sleep(Duration::from_millis(2500));
    }
    Ok(0)
}
