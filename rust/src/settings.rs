//! Settings, in the same settings.json the C# version uses, so either version can read the other's file.

use crate::lang::Language;
use crate::protocol::mdns::AirPlayDevice;
use crate::protocol::session::SAMPLE_RATE;
use crate::sync::lock;
use crate::{log, t};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::{env, fs};

pub const MIN_BUFFER_MS: u32 = 50;
pub const MAX_BUFFER_MS: u32 = 2000;
pub const DEFAULT_LOW_BUFFER_MS: u32 = 120;
pub const DEFAULT_BALANCED_BUFFER_MS: u32 = 200;
pub const DEFAULT_STABLE_BUFFER_MS: u32 = 1000;

static FOLDER: LazyLock<PathBuf> = LazyLock::new(|| {
    // Tests must not touch the real settings or log.
    if cfg!(test) {
        return env::temp_dir().join(format!("podbridge-test-{}", std::process::id()));
    }
    PathBuf::from(env::var_os("LOCALAPPDATA").unwrap_or_default()).join("PodBridge")
});

pub fn folder() -> &'static Path {
    &FOLDER
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatencyMode {
    Low = 0,
    Balanced = 1,
    Stable = 2,
}

impl LatencyMode {
    pub const ALL: [LatencyMode; 3] = [LatencyMode::Low, LatencyMode::Balanced, LatencyMode::Stable];
}

/// Enums are numbers in settings.json. An unknown number (from a newer version) becomes the first value.
macro_rules! number_enum {
    ($name:ty, $from:expr) => {
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_u8(*self as u8)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                Ok($from(u64::deserialize(d)?))
            }
        }
    };
}
number_enum!(LatencyMode, |v: u64| *LatencyMode::ALL.get(v as usize).unwrap_or(&LatencyMode::Low));
number_enum!(Language, Language::from_number);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LocalAudioSnapshot {
    pub device_id: String,
    pub volume: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Settings {
    pub client_id: String,
    pub last_device_id: Option<String>,
    pub known_devices: Vec<AirPlayDevice>,
    pub latency: LatencyMode,
    pub language: Language,
    pub low_buffer_ms: u32,
    pub balanced_buffer_ms: u32,
    pub stable_buffer_ms: u32,
    pub volume_keys: bool,
    /// QoS tags on the stream's packets and Wi-Fi streaming mode while streaming.
    pub network_priority: bool,
    /// PodBridge's own stereo pair: the HomePods that play the left and the right channel.
    pub stereo_left_id: Option<String>,
    pub stereo_right_id: Option<String>,
    /// Colors picked in the panel, by HomePod ID; the others are recognized.
    pub pod_colors: BTreeMap<String, String>,
    pub first_run_done: bool,
    pub auto_update: bool,
    /// Seconds since 1970. The C# version keeps its own "LastUpdateCheck", which is preserved in `other`.
    pub last_update_check_unix: u64,
    /// Saved so the computer's speakers do not stay muted if the app crashes.
    pub pending_restore: Option<LocalAudioSnapshot>,
    /// Outputs that were unplugged before they could be restored, such as Bluetooth headphones; done when they return.
    pub unrestored: Vec<LocalAudioSnapshot>,
    /// Entries this version does not know are written back unchanged.
    #[serde(flatten)]
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            client_id: new_client_id(),
            last_device_id: None,
            known_devices: Vec::new(),
            latency: LatencyMode::Low,
            language: Language::system_default(),
            low_buffer_ms: DEFAULT_LOW_BUFFER_MS,
            balanced_buffer_ms: DEFAULT_BALANCED_BUFFER_MS,
            stable_buffer_ms: DEFAULT_STABLE_BUFFER_MS,
            volume_keys: true,
            network_priority: true,
            stereo_left_id: None,
            stereo_right_id: None,
            pod_colors: BTreeMap::new(),
            first_run_done: false,
            auto_update: true,
            last_update_check_unix: 0,
            pending_restore: None,
            unrestored: Vec::new(),
            other: Default::default(),
        }
    }
}

fn new_client_id() -> String {
    let mut bytes = crate::protocol::random::<6>();
    bytes[0] = bytes[0] & 0xFE | 0x02; // Locally administered MAC format
    bytes.map(|b| format!("{b:02X}")).join(":")
}

impl Settings {
    pub fn buffer_ms(&self, mode: LatencyMode) -> u32 {
        match mode {
            LatencyMode::Low => self.low_buffer_ms,
            LatencyMode::Balanced => self.balanced_buffer_ms,
            LatencyMode::Stable => self.stable_buffer_ms,
        }
    }

    pub fn latency_frames(&self) -> u32 {
        self.buffer_ms(self.latency) * SAMPLE_RATE / 1000
    }

    pub fn latency_label(&self) -> String {
        let estimate = estimate_end_to_end_ms(self.buffer_ms(self.latency));
        if estimate < 1000 {
            let ms = round_to_ten(estimate);
            t!("about {ms} ms", "yaklaşık {ms} ms", "約 {ms} 毫秒")
        } else {
            let s = format!("{:.1}", estimate as f64 / 1000.0);
            let comma = s.replace('.', ",");
            t!("about {s} s", "yaklaşık {comma} sn", "約 {s} 秒")
        }
    }

    fn parse(json: &str) -> Option<Settings> {
        let mut settings: Settings = serde_json::from_str(json).ok()?;
        for value in [&mut settings.low_buffer_ms, &mut settings.balanced_buffer_ms, &mut settings.stable_buffer_ms] {
            *value = (*value).clamp(MIN_BUFFER_MS, MAX_BUFFER_MS);
        }
        Some(settings)
    }

    fn save(&self) {
        let write = || -> std::io::Result<()> {
            fs::create_dir_all(folder())?;
            let temporary = folder().join("settings.json.tmp");
            fs::write(&temporary, serde_json::to_string_pretty(self)?)?;
            fs::rename(temporary, folder().join("settings.json"))
        };
        if let Err(e) = write() {
            log!("Could not save settings: {e}");
        }
    }
}

pub fn round_to_ten(ms: u32) -> u32 {
    (ms + 5) / 10 * 10
}

/// Linear interpolation between microphone measurements on a HomePod mini over Wi-Fi.
/// Above the last measurement it is assumed to grow one-to-one with the buffer.
pub fn estimate_end_to_end_ms(buffer_ms: u32) -> u32 {
    const MEASURED: [(u32, u32); 4] = [(50, 270), (120, 420), (200, 570), (400, 838)];
    let (last_buffer, last_total) = MEASURED[3];
    if buffer_ms >= last_buffer {
        return last_total + buffer_ms - last_buffer;
    }
    for pair in MEASURED.windows(2) {
        let ((b0, e0), (b1, e1)) = (pair[0], pair[1]);
        if buffer_ms <= b1 {
            return e0 + buffer_ms.saturating_sub(b0) * (e1 - e0) / (b1 - b0);
        }
    }
    last_total
}

/// The settings shared by the UI and the streaming threads.
pub struct Store {
    settings: Mutex<Settings>,
    /// False for the commands that draw the UI into an image: they must not overwrite the user's settings.
    persist: bool,
}

impl Store {
    pub fn load() -> Store {
        let settings = fs::read_to_string(folder().join("settings.json")).ok().and_then(|json| Settings::parse(&json));
        Store { settings: Mutex::new(settings.unwrap_or_default()), persist: true }
    }

    #[cfg(test)]
    pub fn in_memory(settings: Settings) -> Store {
        Store { settings: Mutex::new(settings), persist: false }
    }

    pub fn get(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn read<T>(&self, f: impl FnOnce(&Settings) -> T) -> T {
        f(&lock(&self.settings))
    }

    /// Changes the settings and saves them.
    pub fn update<T>(&self, f: impl FnOnce(&mut Settings) -> T) -> T {
        let mut settings = lock(&self.settings);
        let result = f(&mut settings);
        if self.persist {
            settings.save();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang;

    #[test]
    fn latency_presets() {
        let mut s = Settings { low_buffer_ms: 100, ..Default::default() };
        assert_eq!(s.latency_frames(), 4410);
        for (buffer, total) in [(50, 270), (120, 420), (200, 570), (400, 838), (160, 495), (1000, 1438)] {
            assert_eq!(estimate_end_to_end_ms(buffer), total);
        }
        s.latency = LatencyMode::Stable;
        lang::set(Language::English);
        assert_eq!(s.latency_label(), "about 1.4 s");
        lang::set(Language::Turkish);
        assert_eq!(s.latency_label(), "yaklaşık 1,4 sn");
        lang::set(Language::TraditionalChinese);
        assert_eq!(s.latency_label(), "約 1.4 秒");
        lang::set(Language::English);
    }

    /// A file written by the C# version, including fields this version does not use.
    #[test]
    fn reads_the_csharp_settings_file() {
        let json = r#"{
          "ClientId": "02:11:22:33:44:55", "LastDeviceId": "AA:BB",
          "KnownDevices": [{"IsHomePod": true, "PairId": null, "PairName": null, "PairLeader": false,
                            "Id": "AA:BB", "Name": "Salon", "Model": "AudioAccessory5,1", "Address": "192.168.1.50", "Port": 7000}],
          "Latency": 2, "Language": 1, "LowBufferMs": 10, "BalancedBufferMs": 200, "StableBufferMs": 9999,
          "MuteLocal": false, "VolumeKeys": true, "NetworkPriority": true, "StereoLeftId": null, "StereoRightId": null,
          "AutoConnect": true, "FirstRunDone": true, "AutoUpdate": false, "LastUpdateCheck": "2026-12-31T10:11:12.1234567Z",
          "PendingRestore": {"DeviceId": "x", "Volume": 0.25, "Muted": true}
        }"#;
        let s = Settings::parse(json).unwrap();
        assert_eq!(
            (s.client_id.as_str(), s.latency, s.language),
            ("02:11:22:33:44:55", LatencyMode::Stable, Language::Turkish)
        );
        assert_eq!((s.low_buffer_ms, s.stable_buffer_ms), (MIN_BUFFER_MS, MAX_BUFFER_MS));
        assert!(s.volume_keys && !s.auto_update);
        assert!(s.known_devices[0].is_home_pod());
        assert_eq!(s.pending_restore.as_ref().unwrap().volume, 0.25);

        let written: serde_json::Value = serde_json::to_value(&s).unwrap();
        assert_eq!(written["LastUpdateCheck"], "2026-12-31T10:11:12.1234567Z");
        assert_eq!(written["Latency"], 2);
        assert_eq!(written["KnownDevices"][0]["Address"], "192.168.1.50");
    }
}
