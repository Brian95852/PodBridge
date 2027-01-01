//! Connects the tray icon, the panel and the engine. Everything here runs on the thread with the message loop; other
//! threads post messages to the main window.

use crate::audio::devices;
use crate::audio::speakers::{self, Speaker};
use crate::engine::{BridgeEngine, BridgeState};
use crate::lang::{self, Language};
use crate::protocol::mdns::{self, AirPlayDevice};
use crate::settings::{self, LatencyMode, Store};
use crate::sync::{Cancel, lock};
use crate::ui::flyout::{Flyout, View};
use crate::ui::menu::{self, Item};
use crate::ui::osd::VolumeOsd;
use crate::ui::tray::{Badge, Tray};
use crate::ui::{glyphs, groups, presets, shell};
use crate::updater::{self, UpdateInfo, Version};
use crate::{driver, firewall, install, log, status, t};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Media::Audio::eRender;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

pub const WM_TRAY: u32 = WM_APP + 1;
const WM_ENGINE: u32 = WM_APP + 2;
const WM_DEVICES: u32 = WM_APP + 3;
pub const WM_SHOW_PANEL: u32 = WM_APP + 4;
const WM_UPDATE: u32 = WM_APP + 5;

const BROWSE_TIMER: usize = 1;
const UPDATE_TIMER: usize = 2;
const QUIET_TIMER: usize = 3;
const SPEAKER_TIMER: usize = 4;
const BROWSE_INTERVAL_MS: u32 = 30_000;
const BROWSE_WINDOW: Duration = Duration::from_millis(1800);
const UPDATE_INTERVAL_SECONDS: u64 = 24 * 3600;

const HOTKEY_TOGGLE: i32 = 1;
const HOTKEY_UP: i32 = 2;
const HOTKEY_DOWN: i32 = 3;
const HOTKEY_MUTE: i32 = 4;
const VOLUME_STEP: f64 = 2.0;

/// Everything the user can click in the panel and the menus.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    OpenPanel,
    OpenLogFolder,
    SetLanguage(Language),
    CheckForUpdates,
    InstallUpdate,
    ToggleAutoUpdate,
    ToggleNetworkPriority,
    Uninstall,
    Exit,
    StereoMenu,
    SetStereoLeft(String),
    SetStereoRight(String),
    ClearStereo,
    ToggleDevice(String),
    ColorMenu(String),
    /// The HomePod's ID and the color; None: the one it announces.
    SetColor(String, Option<&'static str>),
    Allow,
    EditPresets,
    SetLatency(LatencyMode),
    ToggleVolumeKeys,
    ToggleAutoStart,
}

enum UpdateResult {
    UpToDate,
    Ready(Version),
    Unverified,
    Failed(String),
}

/// Results of background work, picked up when the matching message arrives.
#[derive(Default)]
struct Mailbox {
    devices: Option<Vec<AirPlayDevice>>,
    update: Option<(UpdateResult, bool)>,
}

pub struct App {
    main: HWND,
    store: Arc<Store>,
    pub engine: BridgeEngine,
    pub flyout: Flyout,
    pub osd: VolumeOsd,
    tray: Tray,
    mailbox: Arc<Mutex<Mailbox>>,
    devices: RefCell<Vec<AirPlayDevice>>,
    browsing: Cell<bool>,
    /// The first search of a run is not over yet.
    starting: Cell<bool>,
    /// The HomePods' outputs in Windows.
    speakers: RefCell<Vec<Speaker>>,
    /// The ID of the one that is the default output, once that has been acted on.
    on_speaker: RefCell<Option<String>>,
    last: RefCell<(BridgeState, Option<String>)>,
    volume_keys_taken: Cell<bool>,
    updating: Cell<bool>,
    update_ready: Cell<Option<Version>>,
    update_announced: Cell<bool>,
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

pub fn current() -> Option<Rc<App>> {
    APP.with_borrow(Clone::clone)
}

/// A window handle that other threads may post to.
#[derive(Clone, Copy)]
pub struct Poster(HWND);

unsafe impl Send for Poster {}
unsafe impl Sync for Poster {}

impl Poster {
    pub fn post(&self, message: u32) {
        let _ = unsafe { PostMessageW(Some(self.0), message, WPARAM(0), LPARAM(0)) };
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if let Some(app) = current()
        && app.handle(message, w, l)
    {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

fn unix_time() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Starts the app and runs it until the user exits. `started` gets a handle for posting WM_SHOW_PANEL.
pub fn run(store: Store, after_update: bool, started: impl FnOnce(Poster)) {
    let store = Arc::new(store);
    menu::follow_dark_theme();

    // A normal hidden window, not a message-only one: those do not hear about sleep, theme changes and Explorer restarts.
    let main = shell::create_window(w!("PodBridge.Main"), procedure, "PodBridge", WS_POPUP, WS_EX_TOOLWINDOW, false);
    let poster = Poster(main);
    let app = Rc::new(App {
        main,
        engine: BridgeEngine::new(store.clone(), move || poster.post(WM_ENGINE)),
        flyout: Flyout::new(),
        osd: VolumeOsd::new(),
        tray: Tray::new(main),
        mailbox: Arc::default(),
        devices: RefCell::default(),
        browsing: Cell::new(false),
        starting: Cell::new(true),
        speakers: RefCell::default(),
        on_speaker: RefCell::default(),
        last: RefCell::default(),
        volume_keys_taken: Cell::new(false),
        updating: Cell::new(false),
        update_ready: Cell::new(None),
        update_announced: Cell::new(false),
        store,
    });
    APP.set(Some(app.clone()));
    app.rebuild_devices();
    app.start(after_update);
    started(poster);
    drop(app);

    let mut message = MSG::default();
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            if presets::dialog_message(&message) {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    APP.set(None);
}

/// The HomePod output that is the Windows output; None if that is another one.
fn chosen_speaker() -> windows::core::Result<Option<String>> {
    Ok(devices::speaker_id(&devices::default_device(&devices::enumerator()?, eRender)?))
}

impl App {
    fn start(&self, after_update: bool) {
        unsafe {
            let modifiers = MOD_ALT | MOD_CONTROL | MOD_NOREPEAT;
            if RegisterHotKey(Some(self.main), HOTKEY_TOGGLE, modifiers, b'P' as u32).is_err() {
                log!("Ctrl+Alt+P is already used by another app");
            }
            SetTimer(Some(self.main), BROWSE_TIMER, BROWSE_INTERVAL_MS, None);
            SetTimer(Some(self.main), SPEAKER_TIMER, 1000, None);
            // First check a minute after start, so startup is not slowed down; then hourly ticks that
            // only go to GitHub once the last check is a day old.
            SetTimer(Some(self.main), UPDATE_TIMER, 60_000, None);
        }
        self.serve_status();
        if self.store.read(|s| !s.first_run_done) {
            self.first_run();
        }
        self.refresh_devices();
        if after_update {
            let version = Version::current();
            self.balloon(
                &t!("Updated to version {version}.", "{version} sürümüne güncellendi.", "已更新至 {version} 版。"),
                false,
            );
        }
    }

    /// For the browser extension and the installer; audio streaming works without it.
    fn serve_status(&self) {
        let (store, engine) = (self.store.clone(), self.engine.status_reader());
        let poster = Poster(self.main);
        let status = move || {
            let status = engine();
            serde_json::json!({
                "app": "PodBridge",
                "streaming": status.state == BridgeState::Streaming,
                "latencyMs": store.read(|s| settings::estimate_end_to_end_ms(s.buffer_ms(s.latency))),
                "device": status.device.map(|d| d.name),
            })
        };
        if let Err(e) = status::serve(status::DEFAULT_PORT, status, move || poster.post(WM_CLOSE)) {
            log!("Could not open the status endpoint for the browser extension: {e}");
        }
    }

    fn first_run(&self) {
        self.store.update(|s| s.first_run_done = true);
        shell::set_auto_start(true);
        shell::create_shortcut(&t!(
            "Streams Windows audio to HomePod",
            "Windows sesini HomePod'a aktarır",
            "將 Windows 音訊串流到 HomePod"
        ));
        self.tray.balloon(
            &t!("PodBridge is ready", "PodBridge hazır", "PodBridge 已就緒"),
            &t!(
                "Choose your HomePod as the output in the Windows sound settings. Ctrl+Alt+P toggles it quickly.",
                "Windows ses ayarlarında çıkış olarak HomePod'unu seç. Ctrl+Alt+P ile hızlıca aç/kapat.",
                "請在 Windows 音效設定中選擇 HomePod 作為輸出裝置。按 Ctrl+Alt+P 可快速開關。"
            ),
            false,
        );
    }

    fn balloon(&self, text: &str, warning: bool) {
        self.tray.balloon("PodBridge", text, warning);
    }

    pub fn view(&self) -> View {
        let status = self.engine.status();
        View {
            devices: self.devices.borrow().clone(),
            needs_permission: status.state == BridgeState::NeedsFirewall || driver::control_path().is_none(),
            status,
            settings: self.store.get(),
            browsing: self.browsing.get(),
            auto_start: shell::auto_start(),
        }
    }

    // ---------------------------------------------------------------- messages

    fn handle(&self, message: u32, w: WPARAM, l: LPARAM) -> bool {
        match message {
            WM_TRAY => match l.0 as u32 {
                WM_LBUTTONUP => self.flyout.toggle(self),
                WM_RBUTTONUP => {
                    let mut at = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut at) };
                    if let Some(action) = menu::show(self.main, at.x, at.y, self.tray_menu()) {
                        self.perform(action);
                    }
                }
                _ => {}
            },
            WM_ENGINE => self.engine_changed(),
            WM_DEVICES => self.devices_found(),
            WM_UPDATE => self.update_checked(),
            WM_SHOW_PANEL => self.flyout.show_near_tray(self),
            WM_TIMER => match w.0 {
                BROWSE_TIMER => {
                    self.engine.restore_left_over_speakers();
                    self.refresh_devices();
                }
                UPDATE_TIMER => {
                    unsafe { SetTimer(Some(self.main), UPDATE_TIMER, 3_600_000, None) };
                    let (on, last) = self.store.read(|s| (s.auto_update, s.last_update_check_unix));
                    if on && unix_time().saturating_sub(last) > UPDATE_INTERVAL_SECONDS {
                        self.check_for_updates(false);
                    }
                }
                SPEAKER_TIMER => self.follow_speaker(),
                QUIET_TIMER => {
                    let _ = unsafe { KillTimer(Some(self.main), QUIET_TIMER) };
                    let idle = matches!(self.engine.status().state, BridgeState::Idle | BridgeState::TakenOver);
                    if idle && !self.flyout.is_visible() {
                        self.install_update(false);
                    }
                }
                _ => {}
            },
            WM_HOTKEY => {
                match w.0 as i32 {
                    HOTKEY_TOGGLE => {
                        self.toggle_last();
                        return true;
                    }
                    HOTKEY_UP => self.engine.step_volume(VOLUME_STEP),
                    HOTKEY_DOWN => self.engine.step_volume(-VOLUME_STEP),
                    HOTKEY_MUTE => self.engine.toggle_mute(),
                    _ => return true,
                }
                // The keys never reach Windows while streaming, so its own volume pop-up does not appear; show ours.
                let status = self.engine.status();
                if status.state == BridgeState::Streaming
                    && let Some(device) = &status.device
                {
                    self.osd.show(status.display_volume(), status.is_muted(), self.picture(device));
                }
            }
            WM_POWERBROADCAST if w.0 as u32 == PBT_APMRESUMEAUTOMATIC => self.engine.resumed_from_sleep(),
            WM_SETTINGCHANGE => {
                self.tray.theme_changed();
                self.flyout.sync(self);
            }
            // Windows is shutting down or the user signs out: give the speakers and the HomePod back.
            // The installer closes the app the same way.
            WM_ENDSESSION if w.0 != 0 => self.quit(),
            WM_CLOSE => self.quit(),
            _ if message == taskbar_created() => self.tray.add(),
            _ => return false,
        }
        true
    }

    fn engine_changed(&self) {
        let status = self.engine.status();
        let name = status.device.as_ref().map_or("", |d| &d.name);
        let (badge, tip) = match status.state {
            BridgeState::Streaming => (Badge::Active, format!("PodBridge: {name}")),
            BridgeState::Idle | BridgeState::Connecting => (Badge::Idle, "PodBridge".into()),
            _ => (Badge::Warn, "PodBridge".into()),
        };
        let in_use = status.device.as_ref().filter(|_| status.state != BridgeState::Idle);
        self.tray.update(badge, in_use.map(|d| self.picture(d)), tip);

        let now = (status.state, status.device.map(|d| d.id));
        if self.last.replace(now.clone()) != now {
            match status.state {
                BridgeState::TakenOver => self.balloon(
                    &t!(
                        "The HomePod switched to another device. Pick it in the panel to take it back.",
                        "HomePod başka bir cihaza geçti. Geri almak için panelden seç.",
                        "HomePod 已切換到其他裝置。如要切換回來，請在面板中選擇它。"
                    ),
                    false,
                ),
                BridgeState::Failed => self.balloon(&status.detail, true),
                BridgeState::NeedsFirewall => self.flyout.show_near_tray(self),
                _ => {}
            }
            self.update_volume_keys();
            // After streaming stops, wait a little so that picking another HomePod is not interrupted by an update.
            if self.update_ready.get().is_some() && matches!(status.state, BridgeState::Idle | BridgeState::TakenOver) {
                unsafe { SetTimer(Some(self.main), QUIET_TIMER, 30_000, None) };
            }
        }
        self.flyout.sync(self);
    }

    /// While streaming (and unless turned off) the volume and mute keys go to PodBridge instead of Windows. Taking the
    /// keys means Windows never unmutes the computer's speakers, so nothing leaks from them.
    fn update_volume_keys(&self) {
        let take = self.engine.status().state == BridgeState::Streaming && self.store.read(|s| s.volume_keys);
        if self.volume_keys_taken.replace(take) == take {
            return;
        }
        // Volume up and down repeat while held, like the Windows keys do; mute does not.
        let keys = [
            (HOTKEY_UP, VK_VOLUME_UP, HOT_KEY_MODIFIERS(0)),
            (HOTKEY_DOWN, VK_VOLUME_DOWN, HOT_KEY_MODIFIERS(0)),
            (HOTKEY_MUTE, VK_VOLUME_MUTE, MOD_NOREPEAT),
        ];
        for (id, key, modifiers) in keys {
            unsafe {
                if !take {
                    let _ = UnregisterHotKey(Some(self.main), id);
                } else if RegisterHotKey(Some(self.main), id, modifiers, key.0 as u32).is_err() {
                    log!("Volume key {:#x} is taken by another app", key.0);
                }
            }
        }
    }

    // ---------------------------------------------------------------- HomePods

    fn rebuild_devices(&self) {
        let list = self
            .store
            .read(|s| groups::build(&s.known_devices, s.stereo_left_id.as_deref(), s.stereo_right_id.as_deref()));
        self.devices.replace(list);
        self.update_speakers();
    }

    pub fn refresh_devices(&self) {
        if self.browsing.replace(true) {
            return;
        }
        let (mailbox, poster) = (self.mailbox.clone(), Poster(self.main));
        thread::spawn(move || {
            let found = mdns::browse(BROWSE_WINDOW, &[], &Cancel::default());
            lock(&mailbox).devices = Some(found);
            poster.post(WM_DEVICES);
        });
        self.flyout.sync(self);
    }

    fn devices_found(&self) {
        let mut found = lock(&self.mailbox).devices.take().unwrap_or_default();
        found.retain(AirPlayDevice::is_home_pod);
        self.browsing.set(false);
        if !found.is_empty() {
            // Devices seen before that are not answering right now stay in the list.
            let mut known = self.store.read(|s| s.known_devices.clone());
            let before = known.clone();
            known.retain(|k| found.iter().all(|f| f.id != k.id));
            known.extend(found);
            known.sort_by(|a, b| a.name.cmp(&b.name));
            if known != before {
                for d in &known {
                    log!("HomePod: {}, {}, color {}", d.name, d.model, d.color.as_deref().unwrap_or("unknown"));
                }
                self.store.update(|s| s.known_devices = known);
                self.rebuild_devices();
            }
        }
        // Tries again with the ones that could not be created.
        self.update_speakers();
        self.starting.set(false);
        self.flyout.sync(self);
    }

    /// Keeps one Windows output per entry in the panel.
    fn update_speakers(&self) {
        let installed = driver::control_path().is_some();
        let devices = self.devices.borrow();
        let wanted = if installed { devices.as_slice() } else { &[] };
        let mut speakers = self.speakers.borrow_mut();
        speakers.retain(|s| s.is_running() && wanted.iter().any(|d| d.id == s.pod && d.name == s.name));
        for device in wanted {
            if speakers.iter().all(|s| s.pod != device.id) {
                speakers.push(Speaker::start(device.id.clone(), device.name.clone()));
            }
        }
    }

    /// Connects when a HomePod's output becomes the Windows output; the engine itself disconnects when it is left.
    /// shortcut: away and back within a second is not noticed, use IMMNotificationClient here if that matters.
    fn follow_speaker(&self) {
        // The first search may still find a new address.
        if self.starting.get() {
            return;
        }
        if self.speakers.borrow().is_empty() {
            self.on_speaker.take();
            return;
        }
        let Ok(speaker) = chosen_speaker() else { return };
        if *self.on_speaker.borrow() == speaker {
            return;
        }
        self.on_speaker.replace(speaker.clone());
        let Some(speaker) = speaker else { return };
        let device = self.devices.borrow().iter().find(|d| speakers::speaker_id(&d.id, &d.name) == speaker).cloned();
        if let Some(device) = device
            && !self.engine.status().is_active_on(&device)
        {
            self.store.update(|s| s.last_device_id = Some(device.id.clone()));
            if firewall::exists() {
                self.engine.connect(device);
            } else {
                // The panel opens with the button for it; an unasked-for consent prompt at sign-in would be odd.
                self.engine.needs_firewall(device);
            }
        }
    }

    fn device(&self, id: &str) -> Option<AirPlayDevice> {
        self.devices.borrow().iter().find(|d| d.id == id).cloned()
    }

    /// Connects only to the HomePod that is the Windows output; for another one, Windows' list of outputs opens.
    fn toggle_device(&self, device: AirPlayDevice) {
        if self.engine.status().is_active_on(&device) {
            self.engine.disconnect();
            return;
        }
        if !firewall::exists() {
            log!("No firewall rule, asking for permission");
            self.request_permission();
            if !firewall::exists() {
                return;
            }
        }
        if chosen_speaker().ok().flatten() == Some(speakers::speaker_id(&device.id, &device.name)) {
            self.engine.connect(device);
        } else {
            let _ = std::process::Command::new("explorer.exe").arg("ms-settings:sound").spawn();
        }
    }

    fn toggle_last(&self) {
        let status = self.engine.status();
        if status.state.is_active() {
            self.engine.disconnect();
            return;
        }
        let last = self.store.read(|s| s.last_device_id.clone());
        let device = last.and_then(|id| self.device(&id)).or_else(|| self.devices.borrow().first().cloned());
        match device {
            Some(device) => self.toggle_device(device),
            None => self.flyout.show_near_tray(self),
        }
    }

    fn request_permission(&self) {
        if let Err(error) = firewall::request() {
            let text = t!(
                "Could not finish the setup.\n\n{error}",
                "Kurulum tamamlanamadı.\n\n{error}",
                "無法完成設定。\n\n{error}"
            );
            shell::message_box(self.main, &text, MB_OK | MB_ICONWARNING);
        }
        self.update_speakers();
    }

    // ---------------------------------------------------------------- menus

    fn tray_menu(&self) -> Vec<Item> {
        let (network_priority, auto_update) = self.store.read(|s| (s.network_priority, s.auto_update));
        // Each language is labeled in its own language.
        let languages =
            [(Language::English, "English"), (Language::Turkish, "Türkçe"), (Language::TraditionalChinese, "繁體中文")]
                .map(|(value, label)| Item::check(label.into(), lang::current() == value, Action::SetLanguage(value)));
        let mut items = vec![
            Item::new(t!("Open panel", "Paneli aç", "開啟面板"), Action::OpenPanel),
            Item::new(t!("Open log folder", "Günlük klasörünü aç", "開啟記錄檔資料夾"), Action::OpenLogFolder),
            Item::Submenu(t!("Language", "Dil", "語言"), languages.into()),
            Item::Separator,
        ];
        items.push(match self.update_ready.get() {
            Some(v) => Item::new(
                t!("Install version {v} and restart", "{v} sürümünü kur ve yeniden başlat", "安裝 {v} 版並重新啟動"),
                Action::InstallUpdate,
            ),
            None => Item::new(t!("Check for updates", "Güncellemeleri denetle", "檢查更新"), Action::CheckForUpdates),
        });
        let label = t!("Update automatically", "Otomatik güncelle", "自動更新");
        items.push(Item::check(label, auto_update, Action::ToggleAutoUpdate));
        let label = t!("Prioritize audio on the network", "Sesi ağda öncelikli gönder", "在網路上優先傳送音訊");
        items.extend([
            Item::check(label, network_priority, Action::ToggleNetworkPriority),
            Item::Separator,
            Item::new(t!("Uninstall…", "Kaldır…", "解除安裝…"), Action::Uninstall),
            Item::new(t!("Exit", "Çıkış", "結束"), Action::Exit),
        ]);
        items
    }

    fn picture(&self, device: &AirPlayDevice) -> glyphs::Picture {
        self.store.read(|s| glyphs::picture(device, &s.pod_colors))
    }

    fn color_menu(&self, device: &AirPlayDevice) -> Vec<Item> {
        let picked = self.store.read(|s| s.pod_colors.get(&device.id).cloned());
        let entry = |label, color: Option<&'static str>| {
            Item::check(label, picked.as_deref() == color, Action::SetColor(device.id.clone(), color))
        };
        let name = &device.name;
        let mut items = vec![
            Item::disabled(t!("Color of {name}", "{name} rengi", "{name} 的顏色")),
            Item::Separator,
            entry(t!("Automatic", "Otomatik", "自動"), None),
        ];
        items.extend(glyphs::colors(&device.model).iter().map(|&(color, _)| {
            let label = match color {
                "white" => t!("White", "Beyaz", "白色"),
                "midnight" => t!("Midnight or space gray", "Gece yarısı veya uzay grisi", "午夜色或太空灰"),
                "blue" => t!("Blue", "Mavi", "藍色"),
                "orange" => t!("Orange", "Turuncu", "橙色"),
                "yellow" => t!("Yellow", "Sarı", "黃色"),
                "green" => t!("Green", "Yeşil", "綠色"),
                "pink" => t!("Pink", "Pembe", "粉紅色"),
                _ => t!("Red", "Kırmızı", "紅色"),
            };
            entry(label, Some(color))
        }));
        items
    }

    fn stereo_menu(&self) -> Vec<Item> {
        let (known, left, right) =
            self.store.read(|s| (s.known_devices.clone(), s.stereo_left_id.clone(), s.stereo_right_id.clone()));
        let title = t!(
            "Stereo with two HomePods (experimental)",
            "İki HomePod ile stereo (deneysel)",
            "使用兩部 HomePod 播放立體聲（實驗性）"
        );
        let mut items = vec![Item::disabled(title), Item::Separator];
        let singles = groups::pairable_singles(&known);
        if singles.len() < 2 {
            items.push(Item::disabled(t!(
                "Needs two HomePods on the network",
                "Ağda iki HomePod gerekli",
                "網路上需要有兩部 HomePod"
            )));
            return items;
        }
        let side = |chosen: &Option<String>, action: fn(String) -> Action| {
            singles
                .iter()
                .map(|d| Item::check(d.name.clone(), chosen.as_ref() == Some(&d.id), action(d.id.clone())))
                .collect()
        };
        items.push(Item::Submenu(t!("Left speaker", "Sol hoparlör", "左聲道喇叭"), side(&left, Action::SetStereoLeft)));
        items.push(Item::Submenu(
            t!("Right speaker", "Sağ hoparlör", "右聲道喇叭"),
            side(&right, Action::SetStereoRight),
        ));
        if left.is_some() || right.is_some() {
            items.push(Item::Separator);
            items.push(Item::new(
                t!("Remove the stereo pair", "Stereo çifti kaldır", "移除立體聲配對"),
                Action::ClearStereo,
            ));
        }
        items
    }

    fn set_stereo(&self, left: Option<String>, right: Option<String>) {
        let complete = left.is_some() && right.is_some();
        self.store.update(|s| (s.stereo_left_id, s.stereo_right_id) = (left, right));
        self.rebuild_devices();
        if complete {
            let text = t!(
                "The stereo pair is now in the panel list.",
                "Stereo çift artık paneldeki listede.",
                "立體聲配對已加入面板清單。"
            );
            self.balloon(&text, false);
        }
    }

    // ---------------------------------------------------------------- actions

    pub fn perform(&self, action: Action) {
        match action {
            Action::OpenPanel => self.flyout.show_near_tray(self),
            Action::OpenLogFolder => {
                let _ = std::process::Command::new("explorer.exe").arg(settings::folder()).spawn();
            }
            Action::SetLanguage(language) => {
                lang::set(language);
                self.store.update(|s| s.language = language);
                self.rebuild_devices();
            }
            Action::CheckForUpdates => self.check_for_updates(true),
            Action::InstallUpdate => self.install_update(true),
            Action::ToggleAutoUpdate => self.store.update(|s| s.auto_update = !s.auto_update),
            Action::ToggleNetworkPriority => {
                let on = self.store.update(|s| {
                    s.network_priority = !s.network_priority;
                    s.network_priority
                });
                log!("Network priority {}", if on { "on" } else { "off" });
                // Applied when a session starts, so an active stream is restarted, like a latency change.
                self.engine.restart_if_streaming();
            }
            Action::Uninstall => return self.uninstall(),
            Action::Exit => return self.quit(),
            Action::StereoMenu => {
                let (owner, x, y) = self.flyout.menu_anchor(&Action::StereoMenu);
                if let Some(action) = menu::show(owner, x, y, self.stereo_menu()) {
                    self.perform(action);
                }
            }
            Action::ColorMenu(id) => {
                // A pair shows its two HomePods, which have their own entries or come from the Home app.
                if let Some(device) = self.device(&id).filter(|d| !d.is_group()) {
                    let (owner, x, y) = self.flyout.menu_anchor(&Action::ToggleDevice(id));
                    if let Some(action) = menu::show(owner, x, y, self.color_menu(&device)) {
                        self.perform(action);
                    }
                }
            }
            Action::SetColor(id, color) => {
                self.store.update(|s| match color {
                    Some(color) => s.pod_colors.insert(id, color.into()),
                    None => s.pod_colors.remove(&id),
                });
                self.engine_changed();
            }
            Action::SetStereoLeft(id) => {
                let right = self.store.read(|s| s.stereo_right_id.clone()).filter(|r| *r != id);
                self.set_stereo(Some(id), right);
            }
            Action::SetStereoRight(id) => {
                let left = self.store.read(|s| s.stereo_left_id.clone()).filter(|l| *l != id);
                self.set_stereo(left, Some(id));
            }
            Action::ClearStereo => self.set_stereo(None, None),
            Action::ToggleDevice(id) => {
                if let Some(device) = self.device(&id) {
                    self.toggle_device(device);
                }
            }
            Action::Allow => {
                self.request_permission();
                let status = self.engine.status();
                if status.state == BridgeState::NeedsFirewall
                    && firewall::exists()
                    && let Some(device) = status.device
                {
                    self.engine.connect(device);
                }
            }
            Action::EditPresets => {
                self.flyout.hide();
                presets::open(&self.store.get(), |values| {
                    let Some(app) = current() else { return };
                    let changed = app.store.update(|s| {
                        let before = s.latency_frames();
                        (s.low_buffer_ms, s.balanced_buffer_ms, s.stable_buffer_ms) =
                            (values.low, values.balanced, values.stable);
                        s.latency_frames() != before
                    });
                    if changed {
                        app.engine.restart_if_streaming();
                    }
                });
            }
            Action::SetLatency(mode) => {
                // Latency is fixed when the session is set up, so an active stream is restarted.
                if self.store.read(|s| s.latency) != mode {
                    self.store.update(|s| s.latency = mode);
                    self.engine.restart_if_streaming();
                }
            }
            Action::ToggleVolumeKeys => {
                self.store.update(|s| s.volume_keys = !s.volume_keys);
                self.engine.refresh_local_output();
                self.update_volume_keys();
            }
            Action::ToggleAutoStart => shell::set_auto_start(!shell::auto_start()),
        }
        self.flyout.sync(self);
    }

    fn uninstall(&self) {
        // Windows asks for confirmation itself and then runs install::clean_up.
        if install::start_uninstaller() {
            return;
        }
        let question = t!(
            "This removes PodBridge's autostart entry, Start menu shortcut, settings and firewall rule. Afterwards you can delete the folder the app is in.\n\nContinue?",
            "PodBridge'in otomatik başlatması, Başlat menüsü kısayolu, ayarları ve güvenlik duvarı kuralı kaldırılacak. Ardından uygulamanın bulunduğu klasörü silebilirsin.\n\nDevam edilsin mi?",
            "這會移除 PodBridge 的開機自動啟動、開始功能表捷徑、設定和防火牆規則。完成後，你可以刪除程式所在的資料夾。\n\n要繼續嗎？"
        );
        if shell::message_box(self.main, &question, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return;
        }
        if (firewall::exists() || driver::is_ours())
            && let Err(error) = firewall::request_removal()
        {
            let text = t!(
                "Could not remove the firewall rule: {error}",
                "Güvenlik duvarı kuralı silinemedi: {error}",
                "無法移除防火牆規則：{error}"
            );
            shell::message_box(self.main, &text, MB_OK | MB_ICONWARNING);
        }
        self.quit();
        shell::remove_traces();
    }

    fn quit(&self) {
        self.tray.remove();
        self.flyout.hide();
        self.engine.shut_down();
        unsafe { PostQuitMessage(0) };
    }

    // ---------------------------------------------------------------- updates

    fn check_for_updates(&self, user_asked: bool) {
        if self.updating.replace(true) {
            return;
        }
        self.store.update(|s| s.last_update_check_unix = unix_time());
        let (mailbox, poster) = (self.mailbox.clone(), Poster(self.main));
        thread::spawn(move || {
            let get = || -> Result<UpdateResult, String> {
                let Some(update) = updater::check()? else { return Ok(UpdateResult::UpToDate) };
                let UpdateInfo { version, .. } = update;
                log!("Update {version} available");
                Ok(if updater::download(&update)? { UpdateResult::Ready(version) } else { UpdateResult::Unverified })
            };
            lock(&mailbox).update = Some((get().unwrap_or_else(UpdateResult::Failed), user_asked));
            poster.post(WM_UPDATE);
        });
    }

    fn update_checked(&self) {
        self.updating.set(false);
        let Some((result, user_asked)) = lock(&self.mailbox).update.take() else { return };
        let (text, warning) = match result {
            UpdateResult::Ready(version) => {
                self.update_ready.set(Some(version));
                return self.install_update(user_asked);
            }
            UpdateResult::UpToDate => {
                let v = Version::current();
                (
                    t!(
                        "You have the latest version ({v}).",
                        "En son sürümü kullanıyorsun ({v}).",
                        "目前已是最新版本（{v}）。"
                    ),
                    false,
                )
            }
            UpdateResult::Unverified => (
                t!(
                    "The update could not be verified and was not installed.",
                    "Güncelleme doğrulanamadı, kurulmadı.",
                    "無法驗證更新檔，因此未安裝。"
                ),
                true,
            ),
            UpdateResult::Failed(error) => {
                // Offline, GitHub unreachable or rate limited: try again at the next check.
                log!("Update check failed: {error}");
                let text = t!(
                    "Could not reach GitHub to check for updates.",
                    "Güncellemeleri kontrol etmek için GitHub'a ulaşılamadı.",
                    "無法連線到 GitHub 檢查更新。"
                );
                (text, true)
            }
        };
        if user_asked {
            self.balloon(&text, warning);
        }
    }

    /// Installs right away unless audio is playing; while streaming it waits for the stream to stop (or the next start
    /// of PodBridge), so music is never cut off by an update.
    fn install_update(&self, user_asked: bool) {
        let Some(version) = self.update_ready.get() else { return };
        if !user_asked && (self.engine.status().state.is_active() || self.flyout.is_visible()) {
            if !self.update_announced.replace(true) {
                let text = t!(
                    "Version {version} is ready. It installs when streaming stops.",
                    "{version} sürümü hazır. Akış durunca kurulacak.",
                    "{version} 版已就緒，停止串流後會自動安裝。"
                );
                self.balloon(&text, false);
            }
            return;
        }
        match updater::apply() {
            Ok(()) => self.quit(),
            Err(error) => {
                log!("Could not install the update: {error}");
                self.update_ready.set(None);
                let text = t!(
                    "Version {version} could not be installed ({error}). Download it from GitHub.",
                    "{version} sürümü kurulamadı ({error}). GitHub'dan indirebilirsin.",
                    "無法安裝 {version} 版（{error}）。請從 GitHub 下載。"
                );
                self.balloon(&text, true);
            }
        }
    }
}

/// The message Explorer sends when it (re)starts and has forgotten all tray icons.
fn taskbar_created() -> u32 {
    static MESSAGE: LazyLock<u32> = LazyLock::new(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    *MESSAGE
}
