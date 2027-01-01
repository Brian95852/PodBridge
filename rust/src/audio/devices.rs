//! Helpers around the Windows audio device API.

use std::marker::PhantomData;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::core::{Error, GUID, PCWSTR, Result};

pub const E_UNSUPPORTED_FORMAT: windows::core::HRESULT = AUDCLNT_E_UNSUPPORTED_FORMAT;

/// Keeps PodBridge out of the volume mixer: it plays nothing but silence. Every stream needs it, because Windows decides
/// with the first one.
const HIDDEN: u32 = AUDCLNT_SESSIONFLAGS_DISPLAY_HIDE;

/// COM for the current thread, released when dropped.
pub struct Com(PhantomData<*const ()>);

impl Com {
    pub fn multithreaded() -> Com {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Com(PhantomData)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

pub fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn default_device(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Result<IMMDevice> {
    #[cfg(test)]
    if flow == eRender {
        return test_device(enumerator);
    }
    unsafe { enumerator.GetDefaultAudioEndpoint(flow, eMultimedia) }
}

/// Tests must not touch the speakers someone is listening to, so they only ever use the device named here.
#[cfg(test)]
fn test_device(enumerator: &IMMDeviceEnumerator) -> Result<IMMDevice> {
    let name = std::env::var("PODBRIDGE_TEST_DEVICE").map_err(|_| Error::empty())?;
    outputs(enumerator)?.into_iter().find(|d| friendly_name(d).contains(&name)).ok_or(Error::empty())
}

#[cfg(test)]
pub fn outputs(enumerator: &IMMDeviceEnumerator) -> Result<Vec<IMMDevice>> {
    unsafe {
        let all = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        (0..all.GetCount()?).map(|i| all.Item(i)).collect()
    }
}

pub fn device_by_id(enumerator: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice> {
    let id = crate::win::wide(id);
    unsafe { enumerator.GetDevice(PCWSTR(id.as_ptr())) }
}

pub fn device_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let id = device.GetId()?;
        let text = id.to_string().map_err(|_| Error::empty());
        CoTaskMemFree(Some(id.0.cast()));
        text
    }
}

fn property(device: &IMMDevice, key: &PROPERTYKEY) -> Option<String> {
    let value = unsafe { device.OpenPropertyStore(STGM_READ).and_then(|store| store.GetValue(key)) };
    value.ok().map(|value| value.to_string())
}

pub fn friendly_name(device: &IMMDevice) -> String {
    property(device, &PKEY_Device_FriendlyName).unwrap_or("?".into())
}

/// The ID given in `speakers.rs` if the output stands for a HomePod.
pub fn speaker_id(device: &IMMDevice) -> Option<String> {
    const SPEAKER_ID: PROPERTYKEY =
        PROPERTYKEY { fmtid: GUID::from_u128(0xf4b15b6f_8c3f_48b6_a115_42fde19ef05b), pid: 0 };
    property(device, &SPEAKER_ID).filter(|id| id.starts_with("PodBridge-"))
}

/// The shared-mode format of a device; Windows allocates it, so it is freed on drop.
pub struct MixFormat(*mut WAVEFORMATEX);

impl MixFormat {
    pub fn of(client: &IAudioClient) -> Result<MixFormat> {
        Ok(MixFormat(unsafe { client.GetMixFormat()? }))
    }

    pub fn as_ptr(&self) -> *const WAVEFORMATEX {
        self.0
    }

    pub fn rate(&self) -> u32 {
        unsafe { (*self.0).nSamplesPerSec }
    }

    pub fn channels(&self) -> usize {
        unsafe { (*self.0).nChannels as usize }
    }

    /// Windows mixes in 32-bit float; anything else is not expected.
    pub fn require_float(&self) -> Result<()> {
        const FLOAT: u16 = 3;
        const EXTENSIBLE: u16 = 0xFFFE;
        let (tag, bits) = unsafe { ((*self.0).wFormatTag, (*self.0).wBitsPerSample) };
        if bits == 32 && (tag == FLOAT || tag == EXTENSIBLE) { Ok(()) } else { Err(E_UNSUPPORTED_FORMAT.into()) }
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

/// Plays on a device. The caller tops the buffer up regularly with `fill`.
pub struct Player {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
    channels: usize,
    pub rate: u32,
}

impl Player {
    pub fn start(device: &IMMDevice, buffer_ms: i64) -> Result<Player> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = MixFormat::of(&client)?;
            format.require_float()?;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, HIDDEN, buffer_ms * 10_000, 0, format.as_ptr(), None)?;
            let render: IAudioRenderClient = client.GetService()?;
            let player = Player {
                capacity: client.GetBufferSize()?,
                client,
                render,
                channels: format.channels(),
                rate: format.rate(),
            };
            player.fill_silence()?;
            player.client.Start()?;
            Ok(player)
        }
    }

    fn free(&self) -> Result<u32> {
        Ok(self.capacity - unsafe { self.client.GetCurrentPadding()? })
    }

    pub fn fill_silence(&self) -> Result<()> {
        let frames = self.free()?;
        if frames > 0 {
            unsafe {
                self.render.GetBuffer(frames)?;
                self.render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
        }
        Ok(())
    }

    /// Fills the free part of the buffer, calling `sample` once per frame; every channel plays the same.
    pub fn fill(&self, mut sample: impl FnMut() -> f32) -> Result<()> {
        let frames = self.free()?;
        if frames > 0 {
            unsafe {
                let data = self.render.GetBuffer(frames)?.cast::<f32>();
                let data = std::slice::from_raw_parts_mut(data, frames as usize * self.channels);
                data.chunks_exact_mut(self.channels).for_each(|frame| frame.fill(sample()));
                self.render.ReleaseBuffer(frames, 0)?;
            }
        }
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

/// Records from a device: a microphone, or with `loopback` what an output device plays.
pub struct Recorder {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    pub channels: usize,
    pub rate: u32,
}

impl Recorder {
    pub fn start(device: &IMMDevice, loopback: bool, buffer_ms: i64) -> Result<Recorder> {
        unsafe {
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = MixFormat::of(&client)?;
            format.require_float()?;
            let flags = HIDDEN | if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, buffer_ms * 10_000, 0, format.as_ptr(), None)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Recorder { client, capture, channels: format.channels(), rate: format.rate() })
        }
    }

    /// Passes the next block of interleaved samples on; false if nothing is waiting. Silent blocks come as zeros.
    pub fn read(&self, scratch: &mut Vec<f32>) -> Result<bool> {
        unsafe {
            if self.capture.GetNextPacketSize()? == 0 {
                return Ok(false);
            }
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
            self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let length = frames as usize * self.channels;
            scratch.clear();
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || length == 0 {
                scratch.resize(length, 0.0);
            } else {
                scratch.extend_from_slice(std::slice::from_raw_parts(data.cast::<f32>(), length));
            }
            self.capture.ReleaseBuffer(frames)?;
            Ok(true)
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}
