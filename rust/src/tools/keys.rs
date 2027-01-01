//! PodBridge --probe-keys: checks the volume key handling without a HomePod. Presses the volume and mute keys in software
//! while they are claimed the way PodBridge claims them during streaming, and checks that they arrive and that the
//! computer's speakers are neither unmuted nor changed. Volume and mute are restored afterwards.

use super::SavedVolume;
use crate::audio::devices;
use crate::audio::local_output::LocalOutputControl;
use crate::settings::{Settings, Store};
use crate::sync::lock;
use crate::win::AnyResult;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::eRender;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};

const KEYS: [(i32, VIRTUAL_KEY, &str); 3] =
    [(1, VK_VOLUME_UP, "up"), (2, VK_VOLUME_DOWN, "down"), (3, VK_VOLUME_MUTE, "mute")];

fn press(key: VIRTUAL_KEY) {
    for flags in [KEYEVENTF_EXTENDEDKEY, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP] {
        unsafe { keybd_event(key.0 as u8, 0, flags, 0) };
    }
}

pub fn run() -> AnyResult<i32> {
    let device = devices::default_device(&devices::enumerator()?, eRender)?;
    let id = devices::device_id(&device)?;
    let speakers = SavedVolume::of(&device)?;
    let (original_volume, original_mute) = (speakers.volume, speakers.muted);
    let level = || unsafe { speakers.endpoint.GetMasterVolumeLevelScalar() };
    let muted = || unsafe { speakers.endpoint.GetMute().map(|m| m.as_bool()) };
    println!(
        "Device: {}, volume {:.0}%, muted {original_mute}",
        devices::friendly_name(&device),
        original_volume * 100.0
    );

    let mut failures = 0;
    let mut check = |name: &str, ok: bool| {
        println!("{} {name}", if ok { "pass" } else { "FAIL" });
        failures += !ok as i32;
    };

    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    let output =
        LocalOutputControl::start(Arc::new(Store::in_memory(Settings::default())), move |p| lock(&record).push(p));

    // 1. Keys claimed as during streaming: they arrive here and never reach the speakers.
    output.attach(id.clone(), 30.0, true, true);
    sleep(Duration::from_millis(300));
    let before = level()?;
    let claimed = KEYS.iter().all(|&(id, key, _)| unsafe {
        let modifiers = if key == VK_VOLUME_MUTE { MOD_NOREPEAT } else { HOT_KEY_MODIFIERS(0) };
        RegisterHotKey(None, id, modifiers, key.0 as u32).is_ok()
    });
    check("volume and mute keys can be claimed", claimed);
    let (mut received, mut unmuted) = (Vec::new(), false);
    if claimed {
        for key in [VK_VOLUME_UP, VK_VOLUME_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE] {
            press(key);
            let until = Instant::now() + Duration::from_millis(300);
            while Instant::now() < until {
                let mut message = MSG::default();
                while unsafe { PeekMessageW(&mut message, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }.as_bool() {
                    received.extend(KEYS.iter().find(|k| k.0 == message.wParam.0 as i32).map(|k| k.2));
                }
                unmuted |= !muted()?;
                sleep(Duration::from_millis(2));
            }
        }
    }
    KEYS.iter().for_each(|k| drop(unsafe { UnregisterHotKey(None, k.0) }));
    println!("     keys received: {}", received.join(", "));
    check("all four key presses reach PodBridge", received == ["up", "up", "down", "mute"]);
    check("speakers never unmuted (nothing plays from the computer)", !unmuted);
    check("Windows volume not changed by the keys", (level()? - before).abs() < 0.001);

    // 2. The taskbar slider still drives the HomePod while linked.
    let values_after = |scalar: f32| -> AnyResult<Vec<f64>> {
        lock(&seen).clear();
        speakers.set_volume(scalar)?;
        sleep(Duration::from_millis(500));
        Ok(lock(&seen).clone())
    };
    let values = values_after(0.44)?;
    check("taskbar slider reaches the HomePod", values.last().is_some_and(|v| (v - 44.0).abs() < 1.0));
    speakers.set_mute(false)?;
    sleep(Duration::from_millis(300));
    check("speakers are muted again after something unmutes them", muted()?);

    // 3. With the option off, Windows volume changes stay on the computer.
    output.attach(id, 30.0, true, false);
    sleep(Duration::from_millis(300));
    check("option off: the HomePod is left alone", values_after(0.24)?.is_empty());

    output.detach();
    check("speaker volume and mute restored", (level()? - original_volume).abs() < 0.01 && muted()? == original_mute);
    println!(
        "{}",
        if failures == 0 { "ALL KEY CHECKS PASSED".into() } else { format!("{failures} KEY CHECKS FAILED") }
    );
    Ok((failures > 0) as i32)
}
