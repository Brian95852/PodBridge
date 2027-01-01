//! End-to-end latency measurement: plays clicks on the Windows output and listens for them from the HomePod with the
//! microphone. Microphone data is only searched for peaks in memory and never recorded.

use super::stream::{host, open};
use super::{SavedVolume, number};
use crate::audio::devices::{self, Player, Recorder};
use crate::audio::loopback::LoopbackSource;
use crate::protocol::clock::PreciseTimer;
use crate::protocol::session::{PacketFanout, PcmSource, SAMPLE_RATE};
use crate::win::AnyResult;
use std::f64::consts::TAU;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{eCapture, eRender};

const CLICKS: usize = 12;
const CLICK_HZ: f64 = 2000.0;
const CLICK_LENGTH: f64 = 0.06;
const CLICK_INTERVAL: Duration = Duration::from_millis(1250);

/// PodBridge --measure --ip 192.168.1.50 --latency 8820 --volume 25
pub fn run(args: &[String]) -> AnyResult<i32> {
    let latency = number(args, "--latency", 8820)?;
    let enumerator = devices::enumerator()?;
    let output = devices::default_device(&enumerator, eRender)?;
    let microphone = devices::default_device(&enumerator, eCapture)?;
    println!("Output: {} / Microphone: {}", devices::friendly_name(&output), devices::friendly_name(&microphone));

    let speakers = SavedVolume::of(&output)?;
    speakers.set_mute(true)?;
    let loopback = Arc::new(LoopbackSource::start(Arc::new(|_| {}), |_| {}));
    let session = open(host(args)?, latency, Arc::new(|_| {}))?;
    session.connect()?;
    session.start_streaming(Arc::new(PacketFanout::new(loopback.clone())), Instant::now())?;
    session.set_volume(number(args, "--volume", 25.0)?)?;
    let reported = session.receiver_latency_ms().map_or("?".into(), |ms| ms.to_string());
    println!("Latency reported by the HomePod: {reported} ms, requested buffer: {} ms", latency * 1000 / SAMPLE_RATE);
    sleep(Duration::from_millis(1500));

    let (clicks, levels) = listen(&Player::start(&output, 40)?, &Recorder::start(&microphone, false, 100)?)?;
    let mut results = evaluate(&clicks, &levels);
    results.sort_by(f64::total_cmp);
    match results.as_slice() {
        [] => println!("RESULT: the microphone did not hear the clicks (the HomePod may be too far away)."),
        [min, ..] => println!(
            "RESULT: end-to-end median {:.0} ms, min {min:.0}, max {:.0} ({}/{CLICKS} clicks)",
            results[results.len() / 2],
            results[results.len() - 1],
            results.len()
        ),
    }
    println!(
        "Underruns: {}, retransmits: {}, buffer fill: {} ms",
        loopback.underruns(),
        session.packets_retransmitted(),
        loopback.buffered_ms()
    );
    session.stop();
    Ok(if results.is_empty() { 4 } else { 0 })
}

/// The level at the click frequency over time.
type Levels = Vec<(Instant, f64)>;

/// Plays the clicks and returns when each one went out, and what the microphone heard.
fn listen(player: &Player, recorder: &Recorder) -> AnyResult<(Vec<Instant>, Levels)> {
    let (mut clicks, mut levels) = (Vec::new(), Vec::new());
    let (mut block, mut mono) = (Vec::new(), Vec::new());
    let (mut phase, mut remaining) = (0f64, 0u32);
    // The Goertzel filter measures energy at the click frequency only, so room noise does not mislead us.
    let window = recorder.rate as usize / 500;
    let coefficient = 2.0 * (TAU * CLICK_HZ / recorder.rate as f64).cos();
    let timer = PreciseTimer::new();
    let mut next_click = Instant::now() + Duration::from_millis(800);
    while clicks.len() < CLICKS || Instant::now() < next_click {
        if Instant::now() >= next_click {
            remaining = (player.rate as f64 * CLICK_LENGTH) as u32;
            next_click += CLICK_INTERVAL;
            clicks.push(Instant::now());
        }
        player.fill(|| {
            if remaining == 0 {
                return 0.0;
            }
            remaining -= 1;
            phase = (phase + TAU * CLICK_HZ / player.rate as f64) % TAU;
            (phase.sin() * 0.9) as f32
        })?;
        while recorder.read(&mut block)? {
            let arrived = Instant::now();
            mono.clear();
            mono.extend(block.chunks_exact(recorder.channels).map(|f| f[0] as f64));
            for (i, samples) in mono.chunks_exact(window).enumerate() {
                let (mut s1, mut s2) = (0.0, 0.0);
                for sample in samples {
                    (s1, s2) = (sample + coefficient * s1 - s2, s1);
                }
                let energy = (s1 * s1 + s2 * s2 - coefficient * s1 * s2).max(0.0).sqrt() * 2.0 / window as f64;
                let age = (mono.len() - i * window) as f64 / recorder.rate as f64;
                levels.push((arrived - Duration::from_secs_f64(age), energy));
            }
        }
        timer.wait(Duration::from_millis(2));
    }
    Ok((clicks, levels))
}

fn evaluate(clicks: &[Instant], levels: &[(Instant, f64)]) -> Vec<f64> {
    // Everything before the first click is the quiet room.
    let quiet = levels.iter().take_while(|(t, _)| *t < clicks[0]).map(|(_, level)| *level).fold(0.0, f64::max);
    let threshold = (quiet * 2.5).max(0.002);
    println!("Ambient peak {quiet:.4}, threshold {threshold:.4}");
    let mut results = Vec::new();
    for &click in clicks {
        match levels.iter().find(|(t, level)| *t > click && *t < click + CLICK_INTERVAL && *level >= threshold) {
            Some((heard, level)) => {
                let ms = (*heard - click).as_secs_f64() * 1000.0;
                println!("  click: {ms:.0} ms (peak {level:.3})");
                results.push(ms);
            }
            None => println!("  click: not heard"),
        }
    }
    results
}

/// Plays a tone with the speakers muted and checks whether the endpoint volume changes the loopback level. Because the
/// Windows slider is tied to the HomePod, the level must be independent of it.
pub fn probe_volume() -> AnyResult<i32> {
    let output = devices::default_device(&devices::enumerator()?, eRender)?;
    let speakers = SavedVolume::of(&output)?;
    speakers.set_mute(true)?;
    let loopback = LoopbackSource::start(Arc::new(|_| {}), |_| {});
    let player = Player::start(&output, 100)?;
    let mut phase = 0f64;
    for level in [1.0, 0.5, 0.1, 0.02] {
        speakers.set_volume(level)?;
        let until = Instant::now() + Duration::from_millis(600);
        while Instant::now() < until {
            player.fill(|| {
                phase = (phase + TAU * 1000.0 / player.rate as f64) % TAU;
                (phase.sin() * 0.5) as f32
            })?;
            loopback.read(&mut [0; 882]);
            sleep(Duration::from_millis(10));
        }
        println!("Volume {:.0}%: captured peak {:.3}", level * 100.0, loopback.peak());
    }
    Ok(0)
}
