// Tests run in a console; the app itself has none.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod audio;
mod driver;
mod engine;
mod firewall;
mod install;
mod lang;
mod log;
mod protocol;
mod settings;
mod status;
mod sync;
mod tools;
mod ui;
mod updater;
mod win;

use crate::lang::Language;
use crate::protocol::mdns::AirPlayDevice;
use crate::settings::{Settings, Store};
use crate::tools::{number, option};
use crate::ui::flyout::View;
use crate::win::AnyResult;
use std::process::ExitCode;
use std::{env, thread};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
use windows::Win32::System::Threading::{CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK};
use windows::core::w;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(firewall::REMOVE_ARGUMENT) => {
            return elevated(&args, || {
                driver::remove();
                firewall::change_rule(false)
            });
        }
        Some(driver::INSTALL_ARGUMENT) => {
            return elevated(&args, || firewall::change_rule(true).and_then(|()| driver::install()));
        }
        _ => {}
    }
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    match args.first().map(String::as_str) {
        Some(install::QUIT_ARGUMENT) => {
            install::quit_running();
            return ExitCode::SUCCESS;
        }
        Some(install::CLEAN_UP_ARGUMENT) => {
            install::clean_up();
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    match run_tool(&args) {
        Some(Ok(code)) => return ExitCode::from(code as u8),
        Some(Err(e)) => {
            println!("{e}");
            return ExitCode::FAILURE;
        }
        None => {}
    }
    std::panic::set_hook(Box::new(|info| log!("Unhandled error: {info}")));
    let has = |name: &str| args.iter().any(|a| a == name);
    run_application(has(updater::AFTER_UPDATE_ARGUMENT), has(install::INSTALLED_ARGUMENT));
    ExitCode::SUCCESS
}

fn elevated(args: &[String], change: impl FnOnce() -> windows::core::Result<()>) -> ExitCode {
    ExitCode::from(firewall::apply_elevated(change, args.get(1)) as u8)
}

/// The command-line tools; None if the arguments ask for none of them.
fn run_tool(args: &[String]) -> Option<AnyResult<i32>> {
    let command = args.first()?.as_str();
    if command == updater::AFTER_UPDATE_ARGUMENT {
        return None;
    }
    // A GUI program has no console of its own; use the one it was started from unless the output is redirected.
    unsafe {
        if GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|h| h.is_invalid()) {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    Some(match command {
        "--test" => tools::stream::test(args),
        "--sweep" => tools::stream::sweep(args),
        "--measure" => tools::measure::run(args),
        "--probe-volume" => tools::measure::probe_volume(),
        "--probe-keys" => tools::keys::run(),
        "--audio-status" => tools::audio_status().map(|()| 0),
        "--render-ui" | "--render-osd" | "--render-tray" | "--render-presets" => render(args),
        _ => return None,
    })
}

/// --render-ui, --render-osd, --render-tray and --render-presets <png>: draw a part of the UI into an image.
fn render(args: &[String]) -> AnyResult<i32> {
    let has = |name: &str| args.iter().any(|a| a == name);
    let path = args.get(1).ok_or("file name missing")?;
    let scale = number(args, "--scale", 1.0f32)?;
    ui::gfx::start();
    lang::set(Language::from_code(option(args, "--language")));
    if has("--light") || has("--dark") {
        ui::glyphs::override_theme(has("--light"));
    }
    let pod = |id: &str, name: &str| AirPlayDevice {
        id: id.into(),
        name: name.into(),
        model: option(args, "--model").unwrap_or("AudioAccessory5,1").into(),
        color: option(args, "--color").map(Into::into),
        address: "192.168.1.50".into(),
        port: 7000,
        ..Default::default()
    };
    let picture = ui::glyphs::picture(&pod("1", ""), &Default::default());
    let saved = match args[0].as_str() {
        "--render-osd" => ui::osd::render_to(path, number(args, "--percent", 42.0)?, has("--muted"), picture, scale),
        "--render-tray" => {
            ui::glyphs::render_tray_to(path, (16.0 * scale) as i32, has("--streaming").then_some(picture))
        }
        "--render-presets" => ui::presets::render_to(path, &Settings::default(), scale),
        _ => {
            let (living_room, kitchen) = (pod("1", "Living Room"), pod("2", "Kitchen"));
            let (devices, right) =
                if has("--stereo") { (vec![living_room, kitchen], Some("2")) } else { (vec![living_room], None) };
            let view = View {
                devices: ui::groups::build(&devices, Some("1"), right),
                status: Default::default(),
                settings: Settings::default(),
                browsing: false,
                auto_start: true,
                needs_permission: has("--permission"),
            };
            ui::flyout::render_to(path, &view, scale)
        }
    };
    if saved { Ok(0) } else { Err(format!("could not write {path}").into()) }
}

fn run_application(after_update: bool, just_installed: bool) {
    // The same names as the C# version, so only one of the two runs at a time. Both handles live until the process ends.
    let (mutex, show) = unsafe {
        let mutex = CreateMutexW(None, true, w!(r"Local\PodBridge.Instance")).unwrap_or_default();
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let show = CreateEventW(None, false, false, w!(r"Local\PodBridge.Show")).unwrap_or_default();
        (exists.then_some(mutex), show)
    };
    if let Some(mutex) = mutex {
        // After an update, the previous version started us and is still shutting down; wait for it to let go.
        let free =
            after_update && matches!(unsafe { WaitForSingleObject(mutex, 20_000) }, WAIT_OBJECT_0 | WAIT_ABANDONED);
        if !free {
            if just_installed {
                // The installer has closed the installed version, so this is a copy from another folder.
                lang::set(Store::load().read(|s| s.language));
                let text = t!(
                    "PodBridge is installed, but an older copy is still running. Exit it from its tray icon, then open PodBridge from the Start menu.",
                    "PodBridge kuruldu, ancak eski bir kopyası hâlâ çalışıyor. Tepsi simgesinden çık, ardından PodBridge'i Başlat menüsünden aç.",
                    "PodBridge 已安裝完成，但舊的 PodBridge 還在執行。請先從系統匣圖示結束它，再從開始功能表開啟 PodBridge。"
                );
                ui::shell::message_box(HWND::default(), &text, MB_OK | MB_ICONINFORMATION);
                return;
            }
            let _ = unsafe { SetEvent(show) };
            return;
        }
    }

    let store = Store::load();
    lang::set(store.read(|s| s.language));
    if after_update {
        updater::clean_up_old_version();
        install::record_version();
    } else if store.read(|s| s.auto_update) && updater::staged().is_some() {
        // An update downloaded in an earlier run is installed now, before anything streams.
        match updater::apply() {
            Ok(()) => return,
            Err(e) => log!("Could not install the update: {e}"),
        }
    }

    install::adopt_auto_start();
    ui::gfx::start();
    ui::app::run(store, after_update, |poster| {
        if just_installed {
            poster.post(ui::app::WM_SHOW_PANEL);
        }
        // If the app is launched a second time, the new process exits and the running one shows its panel.
        let show = show.0 as usize;
        thread::spawn(move || {
            while unsafe { WaitForSingleObject(HANDLE(show as _), INFINITE) } == WAIT_OBJECT_0 {
                poster.post(ui::app::WM_SHOW_PANEL);
            }
        });
    });
}
