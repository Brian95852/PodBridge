//! Command-line tools for testing and measuring.

pub mod keys;
pub mod measure;
pub mod stream;

use crate::audio::devices;
use crate::win::AnyResult;
use std::ptr::null;
use std::thread;
use std::time::Duration;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::core::{Interface, Result};

pub fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let index = args.iter().position(|a| a == name)?;
    args.get(index + 1).map(String::as_str)
}

/// The option's value, or the default if it is not given.
pub fn number<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> std::result::Result<T, String> {
    option(args, name).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{name}: invalid value '{v}'")))
}

/// Volume and mute of an output device, put back when dropped.
pub struct SavedVolume {
    pub endpoint: IAudioEndpointVolume,
    pub volume: f32,
    pub muted: bool,
}

impl SavedVolume {
    pub fn of(device: &IMMDevice) -> Result<SavedVolume> {
        unsafe {
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let (volume, muted) = (endpoint.GetMasterVolumeLevelScalar()?, endpoint.GetMute()?.as_bool());
            Ok(SavedVolume { endpoint, volume, muted })
        }
    }

    pub fn set_volume(&self, scalar: f32) -> Result<()> {
        unsafe { self.endpoint.SetMasterVolumeLevelScalar(scalar, null()) }
    }

    pub fn set_mute(&self, mute: bool) -> Result<()> {
        unsafe { self.endpoint.SetMute(mute, null()) }
    }
}

impl Drop for SavedVolume {
    fn drop(&mut self) {
        let _ = self.set_volume(self.volume);
        let _ = self.set_mute(self.muted);
    }
}

/// Lists active output devices and which app is playing where. Changes nothing.
pub fn audio_status() -> AnyResult<()> {
    let enumerator = devices::enumerator()?;
    let fallback = devices::device_id(&devices::default_device(&enumerator, eRender)?)?;
    unsafe {
        let all = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for i in 0..all.GetCount()? {
            let device = all.Item(i)?;
            let meter: IAudioMeterInformation = device.Activate(CLSCTX_ALL, None)?;
            let volume: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None)?;
            let mut peak = 0f32;
            for _ in 0..30 {
                peak = peak.max(meter.GetPeakValue()?);
                thread::sleep(Duration::from_millis(50));
            }
            println!(
                "{}{}: peak {peak:.3}, volume {:.0}%, muted={}",
                devices::friendly_name(&device),
                if devices::device_id(&device)? == fallback { " [DEFAULT]" } else { "" },
                volume.GetMasterVolumeLevelScalar()? * 100.0,
                volume.GetMute()?.as_bool()
            );
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            for n in 0..sessions.GetCount()? {
                let session: IAudioSessionControl2 = sessions.GetSession(n)?.cast()?;
                if session.GetState()? == AudioSessionStateActive {
                    let peak = session.cast::<IAudioMeterInformation>()?.GetPeakValue()?;
                    println!("    {}: peak {peak:.3}", crate::win::process_name(session.GetProcessId()?));
                }
            }
        }
    }
    Ok(())
}
