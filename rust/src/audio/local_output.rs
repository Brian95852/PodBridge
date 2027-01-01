//! While streaming, ties the Windows volume to the HomePod: the volume keys and the taskbar slider control the HomePod
//! directly. Optionally also mutes the computer's speakers. Everything is restored on release.
//! Loopback capture is not affected by the endpoint volume or mute.
//!
//! All device calls happen on one thread, so they cannot overlap and nothing waits on Windows audio with a lock held.

use crate::audio::devices::{self, Com};
use crate::log;
use crate::settings::{LocalAudioSnapshot, Store};
use std::ptr::null;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::{self, JoinHandle};
use windows::Win32::Media::Audio::AUDIO_VOLUME_NOTIFICATION_DATA;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::core::{Result, implement};

const EPSILON: f32 = 0.004;

enum Command {
    Attach { device_id: String, percent: f64, mute: bool, link: bool },
    Reflect(f64),
    Remute,
    RestoreLeftOver,
    Detach(Sender<()>),
    Quit,
}

type OnVolume = Arc<dyn Fn(f64) + Send + Sync>;

pub struct LocalOutputControl {
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl LocalOutputControl {
    /// `on_volume` gets the percentage when the Windows volume is changed by something other than PodBridge.
    pub fn start(store: Arc<Store>, on_volume: impl Fn(f64) + Send + Sync + 'static) -> LocalOutputControl {
        let (commands, receiver) = mpsc::channel();
        let own = commands.clone();
        let on_volume: OnVolume = Arc::new(on_volume);
        let thread = thread::Builder::new()
            .name("Speaker control".into())
            .spawn(move || {
                let _com = Com::multithreaded();
                // Still set if the previous run crashed.
                if store.read(|s| s.pending_restore.is_some()) {
                    store.update(|s| s.unrestored.extend(s.pending_restore.take()));
                }
                restore_left_over(&store);
                let mut attached: Option<Attached> = None;
                for command in receiver {
                    match command {
                        Command::Attach { device_id, percent, mute, link } => {
                            drop(attached.take());
                            match Attached::new(&store, &device_id, percent, mute, link, own.clone(), on_volume.clone())
                            {
                                Ok(new) => attached = Some(new),
                                Err(e) => log!("Could not take over the speakers: {e}"),
                            }
                        }
                        Command::Reflect(percent) => attached.iter().for_each(|a| a.reflect(percent)),
                        Command::Remute => attached.iter().for_each(Attached::remute),
                        Command::RestoreLeftOver => restore_left_over(&store),
                        Command::Detach(done) => {
                            drop(attached.take());
                            let _ = done.send(());
                        }
                        Command::Quit => break,
                    }
                }
            })
            .ok();
        LocalOutputControl { commands, thread }
    }

    pub fn attach(&self, device_id: String, percent: f64, mute: bool, link: bool) {
        let _ = self.commands.send(Command::Attach { device_id, percent, mute, link });
    }

    /// Keeps the Windows indicator in line when the HomePod's volume is changed in PodBridge.
    pub fn reflect(&self, percent: f64) {
        let _ = self.commands.send(Command::Reflect(percent));
    }

    /// Restores outputs that have been plugged in again since.
    pub fn restore_left_over(&self) {
        let _ = self.commands.send(Command::RestoreLeftOver);
    }

    /// Restores the speakers; returns once that is done.
    pub fn detach(&self) {
        let (done, wait) = mpsc::channel();
        if self.commands.send(Command::Detach(done)).is_ok() {
            let _ = wait.recv();
        }
    }
}

impl Drop for LocalOutputControl {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn endpoint_volume(device_id: &str) -> Result<IAudioEndpointVolume> {
    let device = devices::device_by_id(&devices::enumerator()?, device_id)?;
    unsafe { device.Activate(CLSCTX_ALL, None) }
}

fn restore(volume: &IAudioEndpointVolume, saved: &LocalAudioSnapshot) -> Result<()> {
    unsafe {
        volume.SetMasterVolumeLevelScalar(saved.volume, null())?;
        volume.SetMute(saved.muted, null())
    }
}

fn restore_left_over(store: &Store) {
    let mut left = store.read(|s| s.unrestored.clone());
    let before = left.len();
    left.retain(|saved| endpoint_volume(&saved.device_id).and_then(|volume| restore(&volume, saved)).is_err());
    if left.len() < before {
        log!("Restored the speakers left over from an earlier stream");
        store.update(|s| s.unrestored = left);
    }
}

struct Link {
    mute_speakers: bool,
    link_volume: bool,
    last_scalar: AtomicU32,
    remuting: AtomicBool,
    commands: Sender<Command>,
    on_volume: OnVolume,
}

impl Link {
    fn last_scalar(&self) -> f32 {
        f32::from_bits(self.last_scalar.load(Ordering::Relaxed))
    }

    fn set_last_scalar(&self, value: f32) {
        self.last_scalar.store(value.to_bits(), Ordering::Relaxed);
    }
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeWatcher(Arc<Link>);

#[allow(non_snake_case)]
impl IAudioEndpointVolumeCallback_Impl for VolumeWatcher_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        let Some(data) = (unsafe { data.as_ref() }) else { return Ok(()) };
        let link = &self.0;
        // Something unmuted the speakers (volume up does); mute again right away so they do not blare.
        if link.mute_speakers && !data.bMuted.as_bool() && !link.remuting.swap(true, Ordering::AcqRel) {
            let _ = link.commands.send(Command::Remute);
        }
        // The taskbar slider and other apps change the level here; the volume keys are taken by PodBridge directly.
        if link.link_volume && (data.fMasterVolume - link.last_scalar()).abs() > EPSILON {
            link.set_last_scalar(data.fMasterVolume);
            (link.on_volume)(data.fMasterVolume as f64 * 100.0);
        }
        Ok(())
    }
}

struct Attached {
    store: Arc<Store>,
    saved: LocalAudioSnapshot,
    volume: IAudioEndpointVolume,
    watcher: IAudioEndpointVolumeCallback,
    link: Arc<Link>,
}

impl Attached {
    fn new(
        store: &Arc<Store>,
        device_id: &str,
        percent: f64,
        mute: bool,
        link_volume: bool,
        commands: Sender<Command>,
        on_volume: OnVolume,
    ) -> Result<Attached> {
        let volume = endpoint_volume(device_id)?;
        let current = unsafe {
            LocalAudioSnapshot {
                device_id: device_id.to_owned(),
                volume: volume.GetMasterVolumeLevelScalar()?,
                muted: volume.GetMute()?.as_bool(),
            }
        };
        // On disk before anything changes, so a crash cannot leave the speakers muted for good.
        let saved = store.update(|s| {
            // If this output could not be restored earlier, its current state is still the one PodBridge set.
            let earlier = s.unrestored.iter().position(|u| u.device_id == device_id);
            let saved = earlier.map_or(current, |i| s.unrestored.swap_remove(i));
            s.pending_restore = Some(saved.clone());
            saved
        });
        let link = Arc::new(Link {
            mute_speakers: mute,
            link_volume,
            last_scalar: AtomicU32::new(saved.volume.to_bits()),
            remuting: AtomicBool::new(false),
            commands,
            on_volume,
        });
        let attached =
            Attached { store: store.clone(), saved, volume, watcher: VolumeWatcher(link.clone()).into(), link };
        // From here on, an error drops `attached`, which restores the speakers.
        attached.reflect(percent);
        unsafe {
            // Without muting, the speakers simply play at the HomePod's level.
            attached.volume.SetMute(mute, null())?;
            attached.volume.RegisterControlChangeNotify(&attached.watcher)?;
        }
        Ok(attached)
    }

    /// The Windows slider shows the HomePod's level while they are linked.
    fn reflect(&self, percent: f64) {
        if !self.link.link_volume {
            return;
        }
        let scalar = (percent / 100.0) as f32;
        self.link.set_last_scalar(scalar);
        if let Err(e) = unsafe { self.volume.SetMasterVolumeLevelScalar(scalar, null()) } {
            log!("Could not set the Windows volume: {e}");
        }
    }

    fn remute(&self) {
        // Cleared first: an unmute that happens from here on asks again.
        self.link.remuting.store(false, Ordering::Release);
        if let Err(e) = unsafe { self.volume.SetMute(true, null()) } {
            log!("Re-mute: {e}");
        }
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = unsafe { self.volume.UnregisterControlChangeNotify(&self.watcher) };
        let result = restore(&self.volume, &self.saved);
        self.store.update(|s| {
            s.pending_restore = None;
            if let Err(e) = result {
                log!("Could not restore the speakers, trying again when they are back: {e}");
                s.unrestored.push(self.saved.clone());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn unplugged_output_is_not_forgotten() {
        let gone = LocalAudioSnapshot { device_id: "gone".into(), volume: 0.5, muted: false };
        let store = Arc::new(Store::in_memory(Settings { pending_restore: Some(gone), ..Default::default() }));
        let control = LocalOutputControl::start(store.clone(), |_| {});
        control.restore_left_over();
        control.detach();
        assert!(store.read(|s| s.pending_restore.is_none() && s.unrestored.len() == 1));
    }
}
