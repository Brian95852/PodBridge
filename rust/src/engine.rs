//! Runs capture, the sessions and reconnects. A list entry may stand for several HomePods (a stereo pair); each gets
//! its own session, all on one timeline. `changed` is called on background threads.

use crate::audio::devices;
use crate::audio::local_output::{LocalOutputControl, Takeover};
use crate::audio::loopback::LoopbackSource;
use crate::protocol::mdns::{self, AirPlayDevice, ChannelMode, StreamMember};
use crate::protocol::session::{AirPlaySession, CloseReason, Logger, PacketFanout, SessionError, SessionOptions};
use crate::settings::Store;
use crate::sync::{Cancel, lock};
use crate::{log, t};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How often the HomePod is asked whether its volume was changed on the HomePod itself or from a phone.
const VOLUME_POLL: Duration = Duration::from_secs(1);
const BACKOFF_SECONDS: [u64; 6] = [1, 2, 4, 8, 15, 30];
const BROWSE_WINDOW: Duration = Duration::from_secs(2);
const MINIMUM_STABLE_UPTIME: Duration = Duration::from_secs(5);
const RECOVERY_WINDOW: Duration = Duration::from_secs(60);
const STATS_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_VOLUME: f64 = 30.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BridgeState {
    #[default]
    Idle,
    Connecting,
    Streaming,
    Reconnecting,
    /// Another device took over the HomePod; we do not take it back unless the user asks.
    TakenOver,
    NeedsFirewall,
    Failed,
}

impl BridgeState {
    pub fn is_active(self) -> bool {
        matches!(self, BridgeState::Connecting | BridgeState::Streaming | BridgeState::Reconnecting)
    }
}

/// What the UI shows.
#[derive(Clone, Default)]
pub struct Status {
    pub state: BridgeState,
    pub device: Option<AirPlayDevice>,
    pub detail: String,
    /// None until a HomePod has told its volume.
    volume: Option<f64>,
    /// Set while muted in Windows: the level the HomePod returns to.
    muted_from: Option<f64>,
}

impl Status {
    pub fn volume(&self) -> f64 {
        self.volume.unwrap_or(0.0)
    }

    /// The level to show in Windows: while muted, the level the HomePod returns to.
    pub fn display_volume(&self) -> f64 {
        self.muted_from.unwrap_or(self.volume())
    }

    pub fn is_muted(&self) -> bool {
        self.muted_from.is_some()
    }

    pub fn is_active_on(&self, device: &AirPlayDevice) -> bool {
        self.state.is_active() && self.device.as_ref().is_some_and(|d| d.id == device.id)
    }
}

type Sessions = Vec<Arc<AirPlaySession>>;

#[derive(Default)]
struct Live {
    status: Status,
    /// Sessions that play.
    sessions: Sessions,
    /// Sessions that are still being set up; closing them makes a disconnect immediate.
    connecting: Sessions,
    captured_device: Option<String>,
    /// If that output stands for a HomePod, its ID.
    captured_speaker: Option<String>,
}

struct Shared {
    store: Arc<Store>,
    live: Mutex<Live>,
    changed: Box<dyn Fn() + Send + Sync>,
    volume_requests: Sender<()>,
    local_output: LocalOutputControl,
}

struct Run {
    cancel: Cancel,
    thread: Option<JoinHandle<()>>,
}

pub struct BridgeEngine {
    shared: Arc<Shared>,
    run: Mutex<Run>,
}

impl BridgeEngine {
    pub fn new(store: Arc<Store>, changed: impl Fn() + Send + Sync + 'static) -> BridgeEngine {
        let (volume_requests, requests) = mpsc::channel();
        let shared = Arc::new_cyclic(|weak: &std::sync::Weak<Shared>| {
            let weak = weak.clone();
            let on_windows_volume = move |percent, muted| {
                if let Some(shared) = weak.upgrade() {
                    shared.windows_volume(percent, muted);
                }
            };
            Shared {
                local_output: LocalOutputControl::start(store.clone(), on_windows_volume),
                store,
                live: Mutex::default(),
                changed: Box::new(changed),
                volume_requests,
            }
        });
        let weak = Arc::downgrade(&shared);
        // One sender for the volume: requests do not pile up while the slider is dragged, the latest value always goes out.
        // The same thread reads the HomePod's volume, so an old value cannot come back between two changes.
        thread::spawn(move || {
            loop {
                let request = requests.recv_timeout(VOLUME_POLL);
                let Some(shared) = weak.upgrade() else { return };
                if request == Err(RecvTimeoutError::Timeout) {
                    shared.follow_device_volume();
                    continue;
                }
                while requests.try_recv().is_ok() {}
                let (sessions, volume) = {
                    let live = lock(&shared.live);
                    (live.sessions.clone(), live.status.volume())
                };
                send_volume(&sessions, volume);
            }
        });
        BridgeEngine { shared, run: Mutex::new(Run { cancel: Cancel::default(), thread: None }) }
    }

    pub fn status(&self) -> Status {
        lock(&self.shared.live).status.clone()
    }

    /// Reads the status from another thread.
    pub fn status_reader(&self) -> impl Fn() -> Status + Send + Sync + 'static {
        let shared = self.shared.clone();
        move || lock(&shared.live).status.clone()
    }

    /// Starts streaming; a stream that is running is ended first.
    pub fn connect(&self, device: AirPlayDevice) {
        let mut run = lock(&self.run);
        self.cancel(&run);
        let previous = run.thread.take();
        run.cancel = Cancel::default();
        let (shared, cancel) = (self.shared.clone(), run.cancel.clone());
        run.thread = thread::Builder::new()
            .name("Bridge engine".into())
            .spawn(move || {
                if let Some(previous) = previous {
                    let _ = previous.join();
                }
                if !cancel.is_cancelled() {
                    shared.run(device, &cancel);
                }
            })
            .ok();
    }

    /// Instead of `connect` when the firewall rule is missing. A session set up without it gets stuck halfway and keeps
    /// the HomePod busy.
    pub fn needs_firewall(&self, device: AirPlayDevice) {
        lock(&self.shared.live).status.device = Some(device);
        self.shared.set_state(BridgeState::NeedsFirewall, String::new());
    }

    /// Gives back outputs that were unplugged while streaming, once they return.
    pub fn restore_left_over_speakers(&self) {
        self.shared.local_output.restore_left_over();
    }

    fn cancel(&self, run: &Run) {
        run.cancel.cancel();
        let connecting = std::mem::take(&mut lock(&self.shared.live).connecting);
        for session in connecting {
            thread::spawn(move || session.stop());
        }
    }

    /// Returns at once; the state becomes Idle when the HomePod is released.
    pub fn disconnect(&self) {
        self.cancel(&lock(&self.run));
    }

    /// Restarts an active stream so that changed settings take effect.
    pub fn restart_if_streaming(&self) {
        let status = self.status();
        if let (BridgeState::Streaming, Some(device)) = (status.state, status.device) {
            self.connect(device);
        }
    }

    /// After sleep the sessions are dead; closing them now lets new ones start without waiting.
    pub fn resumed_from_sleep(&self) {
        log!("Resumed from sleep");
        let sessions = lock(&self.shared.live).sessions.clone();
        for session in sessions {
            thread::spawn(move || session.close());
        }
    }

    /// Applies a changed "volume keys" setting to an active stream.
    pub fn refresh_local_output(&self) {
        if self.status().state == BridgeState::Streaming {
            self.shared.attach_local_output();
        }
    }

    pub fn set_volume(&self, percent: f64) {
        self.shared.apply_volume(percent);
    }

    /// Ends the stream and restores the speakers. Waits for that, but not forever.
    pub fn shut_down(&self) {
        let thread = {
            let mut run = lock(&self.run);
            self.cancel(&run);
            run.thread.take()
        };
        if let Some(thread) = thread {
            let until = Instant::now() + Duration::from_secs(3);
            while !thread.is_finished() && Instant::now() < until {
                thread::sleep(Duration::from_millis(10));
            }
        }
        self.shared.local_output.detach();
    }
}

fn send_volume(sessions: &[Arc<AirPlaySession>], percent: f64) {
    for_each(sessions, |session| {
        if let Err(e) = session.set_volume(percent) {
            log!("Could not send volume: {e}");
        }
    });
}

fn stop_all(sessions: &[Arc<AirPlaySession>]) {
    for_each(sessions, AirPlaySession::stop);
}

/// Runs the same step on every session at once, so the HomePods of a group stay together.
fn for_each<T: Send>(sessions: &[Arc<AirPlaySession>], f: impl Fn(&Arc<AirPlaySession>) -> T + Sync) -> Vec<T> {
    thread::scope(|scope| {
        let threads: Vec<_> = sessions.iter().map(|s| scope.spawn(|| f(s))).collect();
        threads.into_iter().filter_map(|t| t.join().ok()).collect()
    })
}

/// How one attempt to stream ended.
enum Outcome {
    /// The user (or a new connection) ended it.
    Cancelled,
    /// Shown to the user; no retry.
    Final(BridgeState, String),
    /// Try again.
    Dropped { was_stable: bool, network: bool },
}

impl Shared {
    fn set_state(&self, state: BridgeState, detail: String) {
        log!("State: {state:?} {detail}");
        {
            let status = &mut lock(&self.live).status;
            (status.state, status.detail) = (state, detail);
        }
        (self.changed)();
    }

    fn apply_volume(&self, percent: f64) {
        let percent = percent.clamp(0.0, 100.0);
        {
            let status = &mut lock(&self.live).status;
            (status.volume, status.muted_from) = (Some(percent), None);
        }
        self.local_output.reflect(percent);
        self.volume_changed();
    }

    /// The volume or mute key, the taskbar slider or another app. A muted HomePod is at 0 and remembers its level.
    fn windows_volume(&self, percent: f64, muted: bool) {
        {
            let status = &mut lock(&self.live).status;
            (status.volume, status.muted_from) = if muted { (Some(0.0), Some(percent)) } else { (Some(percent), None) };
        }
        self.volume_changed();
    }

    /// Takes over a volume that was set on the HomePod itself. In a group, the others follow.
    fn follow_device_volume(&self) {
        let (sessions, known) = {
            let live = lock(&self.live);
            (live.sessions.clone(), live.status.volume)
        };
        let Some(known) = known else { return };
        let differs = |s: &Arc<AirPlaySession>| s.volume().ok().flatten().filter(|v| (v - known).abs() >= 1.0);
        let Some(volume) = sessions.iter().find_map(differs) else { return };
        {
            let status = &mut lock(&self.live).status;
            if status.volume != Some(known) {
                return; // Changed here in the meantime; that is about to be sent.
            }
            (status.volume, status.muted_from) = (Some(volume), None);
        }
        log!("Volume set on the HomePod: {volume:.0}%");
        self.local_output.reflect(volume);
        (self.changed)();
        if sessions.len() > 1 {
            send_volume(&sessions, volume);
        }
    }

    fn volume_changed(&self) {
        (self.changed)();
        let _ = self.volume_requests.send(());
    }

    fn attach_local_output(&self) {
        let (device, is_speaker, percent, muted) = {
            let live = lock(&self.live);
            let status = &live.status;
            (live.captured_device.clone(), live.captured_speaker.is_some(), status.display_volume(), status.is_muted())
        };
        if let Some(device) = device {
            // A HomePod's own output makes no sound here; muted, it would look broken in Windows.
            let link = self.store.read(|s| s.volume_keys);
            self.local_output.attach(device, Takeover { percent, muted, silence: !is_speaker, link });
        }
    }

    fn run(self: &Arc<Self>, device: AirPlayDevice, cancel: &Cancel) {
        let (weak, left) = (Arc::downgrade(self), cancel.clone());
        let source = Arc::new(LoopbackSource::start(Arc::new(crate::log::write), move |id| {
            let Some(shared) = weak.upgrade() else { return };
            let output = devices::enumerator().and_then(|e| devices::device_by_id(&e, &id));
            let speaker = output.ok().and_then(|output| devices::speaker_id(&output));
            let streaming = {
                let mut live = lock(&shared.live);
                let before = std::mem::replace(&mut live.captured_speaker, speaker);
                if before.is_some() && before != live.captured_speaker {
                    // The user has left the HomePod's output. Ended here, before the new output is taken over.
                    return left.cancel();
                }
                live.captured_device = Some(id);
                !live.sessions.is_empty()
            };
            if streaming {
                shared.attach_local_output();
            }
        }));
        lock(&self.live).status.device = Some(device.clone());
        self.set_state(BridgeState::Connecting, String::new());

        let (state, detail) = self.keep_streaming(device, &source, cancel);

        source.stop();
        {
            let mut live = lock(&self.live);
            (live.captured_device, live.captured_speaker) = (None, None);
        }
        self.local_output.detach();
        self.set_state(state, detail);
    }

    /// Streams and reconnects until the user stops it or retrying makes no sense; returns the state to end in.
    fn keep_streaming(
        &self,
        device: AirPlayDevice,
        source: &Arc<LoopbackSource>,
        cancel: &Cancel,
    ) -> (BridgeState, String) {
        let mut members = if device.members.is_empty() {
            vec![StreamMember { device, channel: ChannelMode::Stereo }]
        } else {
            device.members
        };
        if members.len() > 1 {
            let names: Vec<_> = members.iter().map(|m| format!("{} ({:?})", m.device.name, m.channel)).collect();
            log!("Group: {}", names.join(", "));
        }
        let mut attempt = 0;
        let mut last_network_drop: Option<Instant> = None;
        loop {
            if attempt > 0 {
                self.resolve(&mut members, cancel);
            }
            let outcome = self.stream_once(&members, source, last_network_drop, cancel);
            {
                let mut live = lock(&self.live);
                live.sessions.clear();
                live.connecting.clear();
            }
            match outcome {
                _ if cancel.is_cancelled() => return (BridgeState::Idle, String::new()),
                Outcome::Cancelled => return (BridgeState::Idle, String::new()),
                Outcome::Final(state, detail) => return (state, detail),
                Outcome::Dropped { was_stable, network } => {
                    // A HomePod that keeps hanging up right away is asked less and less often.
                    if was_stable {
                        attempt = 0;
                    }
                    if network {
                        last_network_drop = Some(Instant::now());
                    }
                }
            }
            self.local_output.detach();
            let wait = BACKOFF_SECONDS[attempt.min(BACKOFF_SECONDS.len() - 1)];
            attempt += 1;
            self.set_state(
                BridgeState::Reconnecting,
                t!("retrying in {wait} s", "{wait} sn içinde yeniden denenecek", "{wait} 秒後重試"),
            );
            if cancel.wait(Duration::from_secs(wait)) {
                return (BridgeState::Idle, String::new());
            }
        }
    }

    /// The DHCP address may have changed, so retries look the HomePods up again over mDNS.
    fn resolve(&self, members: &mut [StreamMember], cancel: &Cancel) {
        let wanted: Vec<_> = members.iter().map(|m| m.device.id.as_str()).collect();
        let devices = mdns::browse(BROWSE_WINDOW, &wanted, cancel);
        for member in members.iter_mut() {
            if let Some(found) = devices.iter().find(|d| d.id == member.device.id) {
                member.device = found.clone();
            }
        }
        // A single HomePod may also have been renamed; a group keeps its own entry.
        if let [member] = members {
            lock(&self.live).status.device = Some(member.device.clone());
        }
    }

    fn stream_once(
        &self,
        members: &[StreamMember],
        source: &Arc<LoopbackSource>,
        last_network_drop: Option<Instant>,
        cancel: &Cancel,
    ) -> Outcome {
        let (sender, closed) = mpsc::channel();
        let sessions = match self.open_sessions(members, &sender, cancel) {
            Ok(sessions) => sessions,
            Err(SessionError::FirewallBlocked) => return Outcome::Final(BridgeState::NeedsFirewall, String::new()),
            Err(SessionError::PairingRejected(text)) => return Outcome::Final(BridgeState::Failed, text),
            Err(e) => {
                log!("Connection error: {e}");
                return Outcome::Dropped { was_stable: false, network: false };
            }
        };

        source.start_fresh();
        let fanout = Arc::new(PacketFanout::new(source.clone()));
        let started = Instant::now();
        for session in &sessions {
            if let Err(e) = session.start_streaming(fanout.clone(), started) {
                log!("Could not start streaming: {e}");
                stop_all(&sessions);
                return Outcome::Dropped { was_stable: false, network: false };
            }
        }
        {
            let mut live = lock(&self.live);
            live.connecting.clear();
            live.sessions = sessions.clone();
            live.status.muted_from = None;
        }

        // The stream already plays at this point; a slow or failed volume query must not tear it down.
        let current = sessions[0].volume().unwrap_or_else(|e| {
            log!("Could not read volume: {e}");
            None
        });
        let volume = {
            let status = &mut lock(&self.live).status;
            *status.volume.insert(current.or(status.volume).unwrap_or(DEFAULT_VOLUME))
        };
        if sessions.len() > 1 {
            // A group plays at one level: the others follow the first HomePod.
            send_volume(&sessions, volume);
        }
        self.attach_local_output();
        self.set_state(BridgeState::Streaming, String::new());

        let mut next_stats = Instant::now() + STATS_INTERVAL;
        let (reason, detail) = loop {
            match closed.recv_timeout(Duration::from_millis(50)) {
                Ok(closed) => break closed,
                Err(RecvTimeoutError::Disconnected) => break (CloseReason::Network, String::new()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            if cancel.is_cancelled() {
                self.release(&sessions);
                return Outcome::Cancelled;
            }
            if Instant::now() >= next_stats {
                next_stats += STATS_INTERVAL;
                let total = |f: fn(&AirPlaySession) -> u64| sessions.iter().map(|s| f(s)).sum::<u64>();
                log!(
                    "Stream: {} packets, {} retransmits, {} underruns, {} capture skips, buffer {} ms",
                    total(AirPlaySession::packets_sent),
                    total(AirPlaySession::packets_retransmitted),
                    source.underruns(),
                    source.skips(),
                    source.buffered_ms()
                );
            }
        };
        let was_stable = started.elapsed() > MINIMUM_STABLE_UPTIME;
        // One HomePod of a group dropped: close the others properly too, then start over together.
        lock(&self.live).sessions.clear();
        stop_all(&sessions);

        // After a network drop the HomePod still holds the old session for a while and may close the new one while it
        // cleans up. That is not another device taking over, so keep retrying in that window.
        let recent_drop = last_network_drop.is_some_and(|t| t.elapsed() < RECOVERY_WINDOW);
        let by_device = reason == CloseReason::DeviceClosed;
        if by_device && was_stable && !recent_drop {
            let text = t!(
                "The HomePod switched to another device",
                "HomePod başka bir cihaza geçti",
                "HomePod 已切換到其他裝置"
            );
            return Outcome::Final(BridgeState::TakenOver, text);
        }
        let note = if recent_drop && by_device { " (right after a network drop, retrying)" } else { "" };
        log!("Session dropped: {reason:?} {detail}{note}");
        Outcome::Dropped { was_stable, network: !by_device }
    }

    /// Connects to every HomePod; a group only plays once all of them are ready.
    fn open_sessions(
        &self,
        members: &[StreamMember],
        closed: &Sender<(CloseReason, String)>,
        cancel: &Cancel,
    ) -> Result<Sessions, SessionError> {
        let settings = self.store.get();
        let client_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PodBridge".into());
        let mut sessions = Sessions::new();
        for member in members {
            let options = SessionOptions {
                client_name: client_name.clone(),
                device_id: settings.client_id.clone(),
                latency_frames: settings.latency_frames(),
                network_priority: settings.network_priority,
                channel: member.channel,
            };
            let prefix = if members.len() > 1 { format!("[{}] ", member.device.name) } else { String::new() };
            let logger: Logger = {
                let prefix = prefix.clone();
                Arc::new(move |line| log!("{prefix}{line}"))
            };
            let address = member.device.address.parse().map_err(|_| SessionError::Io("invalid address".into()))?;
            let session = AirPlaySession::new(address, member.device.port, options, logger)?;
            let closed = closed.clone();
            session.on_closed(move |reason, detail| {
                let _ = closed.send((reason, prefix + &detail));
            });
            sessions.push(session);
        }
        {
            // Checked under the lock: cancel() either sees these sessions or has already set the flag.
            let mut live = lock(&self.live);
            if cancel.is_cancelled() {
                return Err(SessionError::Cancelled);
            }
            live.connecting = sessions.clone();
        }
        let failed = for_each(&sessions, AirPlaySession::connect).into_iter().find_map(Result::err);
        match failed {
            None => Ok(sessions),
            Some(error) => {
                stop_all(&sessions);
                Err(error)
            }
        }
    }

    /// The user disconnects: give the HomePods back in the state they were in.
    fn release(&self, sessions: &[Arc<AirPlaySession>]) {
        self.local_output.detach();
        let muted_from = {
            let mut live = lock(&self.live);
            live.sessions.clear();
            let previous = live.status.muted_from.take();
            live.status.volume = previous.or(live.status.volume);
            previous
        };
        // Muted with the mute key: without this, the HomePods would start silent next time.
        if let Some(volume) = muted_from {
            let sessions = sessions.to_vec();
            let (done, wait) = mpsc::channel();
            thread::spawn(move || {
                send_volume(&sessions, volume);
                let _ = done.send(());
            });
            let _ = wait.recv_timeout(Duration::from_secs(1));
        }
        // TEARDOWN has to go out before the sessions are closed, or the HomePods stay busy for a while.
        stop_all(sessions);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::devices::{Com, Player};
    use crate::protocol::mock_homepod::{Behavior, MockHomePod};
    use crate::settings::{LocalAudioSnapshot, Settings};
    use crate::tools::SavedVolume;
    use std::f64::consts::TAU;
    use windows::Win32::Media::Audio::eRender;

    fn wait_for(what: &str, condition: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(12);
        while !condition() {
            assert!(Instant::now() < until, "timed out waiting for: {what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Everything from the Windows audio device to the HomePod, on a device nobody listens to:
    /// PODBRIDGE_TEST_DEVICE="Steam Streaming Speakers" cargo test real_audio -- --ignored
    #[test]
    #[ignore]
    fn real_audio() {
        let _com = Com::multithreaded();
        let output = devices::default_device(&devices::enumerator().unwrap(), eRender).expect("PODBRIDGE_TEST_DEVICE");
        let speakers = SavedVolume::of(&output).unwrap();
        speakers.set_mute(false).unwrap();
        speakers.set_volume(0.77).unwrap();
        let level = || unsafe { speakers.endpoint.GetMasterVolumeLevelScalar() }.unwrap();
        let muted = || unsafe { speakers.endpoint.GetMute() }.unwrap().as_bool();
        let near = |a: f32, b: f32| (a - b).abs() < 0.011;
        let untouched = || near(level(), 0.77) && !muted();

        let playing = Cancel::default();
        let stop = playing.clone();
        let tone = thread::spawn(move || {
            let _com = Com::multithreaded();
            let output = devices::default_device(&devices::enumerator().unwrap(), eRender).unwrap();
            let (player, mut phase) = (Player::start(&output, 100).unwrap(), 0f64);
            while !stop.wait(Duration::from_millis(5)) {
                let step = TAU * 1000.0 / player.rate as f64;
                player
                    .fill(|| {
                        phase = (phase + step) % TAU;
                        (phase.sin() * 0.5) as f32
                    })
                    .unwrap();
            }
        });

        let pod = MockHomePod::start(0, Behavior::default());
        let device = AirPlayDevice {
            id: "mock".into(),
            name: "Mock".into(),
            address: "127.0.0.1".into(),
            port: pod.port,
            ..Default::default()
        };
        let store = Arc::new(Store::in_memory(Settings { volume_keys: true, ..Default::default() }));
        let engine = BridgeEngine::new(store.clone(), || {});
        let state = |wanted: BridgeState| wait_for(&format!("{wanted:?}"), || engine.status().state == wanted);

        // The speakers are muted and show the HomePod's volume; what they would play arrives at the HomePod.
        engine.connect(device.clone());
        state(BridgeState::Streaming);
        wait_for("speakers taken over", || muted() && near(level(), 0.4));
        assert!(store.read(|s| s.pending_restore.is_some()));
        pod.wait_until("captured tone", |r| r.audio.len() > 400);
        {
            let recorded = lock(&pod.recorded);
            let left: Vec<i16> = recorded.audio[recorded.audio.len() - 125..]
                .iter()
                .flat_map(|p| p.samples.iter().step_by(2))
                .copied()
                .collect();
            let peak = left.iter().max().unwrap();
            assert!((15_000..17_500).contains(peak), "0.5 of full scale, got {peak}");
            let periods = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
            assert!((995..=1005).contains(&periods), "1000 Hz for one second, got {periods}");
        }

        // The volume goes both ways.
        engine.set_volume(20.0);
        pod.wait_until("volume set in PodBridge", |r| r.volume_db == -24.0);
        wait_for("Windows slider follows", || near(level(), 0.2));
        speakers.set_volume(0.6).unwrap();
        pod.wait_until("volume set in Windows", |r| (r.volume_db + 12.0).abs() < 0.1);
        speakers.set_mute(false).unwrap();
        wait_for("speakers muted again", muted);
        lock(&pod.recorded).volume_db = -9.0;
        wait_for("volume set on the HomePod", || {
            (engine.status().display_volume() - 70.0).abs() < 0.1 && near(level(), 0.7)
        });
        engine.set_volume(60.0);
        pod.wait_until("volume set in PodBridge again", |r| (r.volume_db + 12.0).abs() < 0.1);
        // Muting works on a HomePod's own output only; other speakers stay silent anyway.
        engine.shared.windows_volume(60.0, true);
        pod.wait_until("muted in Windows", |r| r.volume_db == -144.0);
        thread::sleep(VOLUME_POLL * 2);
        assert!(engine.status().is_muted(), "reading the volume back keeps the mute");
        engine.shared.windows_volume(62.0, false);
        pod.wait_until("volume key unmutes", |r| (r.volume_db + 11.4).abs() < 0.1);

        // Dropped right after connecting: try again. Dropped later: another device has taken over.
        let dropped = lock(&pod.recorded).audio.len();
        engine.connect(device.clone());
        pod.wait_until("restarted stream", |r| {
            r.audio.len() > dropped + 20 && r.audio[dropped..].iter().any(|p| p.first)
        });
        state(BridgeState::Streaming);
        pod.hang_up();
        state(BridgeState::Reconnecting);
        wait_for("speakers back while reconnecting", untouched);
        state(BridgeState::Streaming);
        thread::sleep(MINIMUM_STABLE_UPTIME + Duration::from_millis(500));
        pod.hang_up();
        state(BridgeState::TakenOver);
        assert!(untouched() && store.read(|s| s.pending_restore.is_none()));

        // Disconnecting releases the HomePod and the speakers.
        engine.connect(device);
        state(BridgeState::Streaming);
        wait_for("speakers taken over again", muted);
        engine.disconnect();
        state(BridgeState::Idle);
        assert!(untouched() && store.read(|s| s.pending_restore.is_none()));
        assert_eq!(lock(&pod.recorded).requests.last().unwrap(), "TEARDOWN");

        // As if the output had been unplugged during a stream: muted, and restored now that it is back.
        let left_over =
            LocalAudioSnapshot { device_id: devices::device_id(&output).unwrap(), volume: 0.77, muted: false };
        speakers.set_volume(0.3).unwrap();
        speakers.set_mute(true).unwrap();
        store.update(|s| s.unrestored = vec![left_over]);
        engine.restore_left_over_speakers();
        wait_for("left-over output restored", || untouched() && store.read(|s| s.unrestored.is_empty()));
        engine.shut_down();

        // A HomePod's own output: the mute arrives along with the level, PodBridge's own changes do not.
        let (sender, changes) = mpsc::channel();
        let control = LocalOutputControl::start(store.clone(), move |p, muted| {
            let _ = sender.send((p.round(), muted));
        });
        let takeover = Takeover { percent: 30.0, muted: false, silence: false, link: true };
        control.attach(devices::device_id(&output).unwrap(), takeover);
        wait_for("output taken over", || near(level(), 0.3) && !muted());
        let quiet = || changes.recv_timeout(Duration::from_millis(400)).is_err();
        assert!(quiet());
        let next = || changes.recv_timeout(Duration::from_secs(2)).unwrap();
        speakers.set_mute(true).unwrap();
        assert_eq!(next(), (30.0, true));
        speakers.set_volume(0.32).unwrap();
        assert_eq!(next(), (32.0, true));
        speakers.set_mute(false).unwrap();
        assert_eq!(next(), (32.0, false));
        speakers.set_mute(true).unwrap();
        assert_eq!(next(), (32.0, true));
        control.reflect(50.0);
        wait_for("volume set in PodBridge unmutes", || near(level(), 0.5) && !muted());
        assert!(quiet());
        control.attach(devices::device_id(&output).unwrap(), Takeover { muted: true, ..takeover });
        wait_for("still muted after a restart of the capture", || near(level(), 0.3) && muted());
        control.detach();
        assert!(untouched());

        playing.cancel();
        tone.join().unwrap();
    }
}
