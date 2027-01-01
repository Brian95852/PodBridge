//! Window and shell plumbing: window classes, start with Windows, the Start menu shortcut, message boxes.

use crate::win::wide;
use crate::{log, settings};
use std::path::PathBuf;
use std::{env, fs, io};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWINDOWATTRIBUTE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, Result, w};

pub type WindowProc = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("PodBridge");

/// Registers a class of its own for the window and creates it, hidden, with a size of zero.
pub fn create_window(
    class: PCWSTR,
    procedure: WindowProc,
    title: &str,
    style: WINDOW_STYLE,
    extended: WINDOW_EX_STYLE,
    shadow: bool,
) -> HWND {
    let title = wide(title);
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default().into();
        let definition = WNDCLASSW {
            style: if shadow { CS_DROPSHADOW } else { WNDCLASS_STYLES(0) },
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(Some(instance), PCWSTR(1 as _)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&definition); // fails harmlessly if the class exists already
        CreateWindowExW(extended, class, PCWSTR(title.as_ptr()), style, 0, 0, 0, 0, None, None, Some(instance), None)
            .unwrap_or_default()
    }
}

/// A DWM attribute that is a 32-bit value. Unknown ones (Windows 10) are ignored by Windows.
pub fn set_dwm(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: u32) {
    let _ = unsafe { DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4) };
}

/// Work area and scale of the monitor the mouse is on, or of the primary one.
pub fn work_area(at_cursor: bool) -> (RECT, f32) {
    let mut point = POINT::default();
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dpi, mut dpi_y) = (96, 96);
    unsafe {
        if at_cursor {
            let _ = GetCursorPos(&mut point);
        }
        let monitor =
            MonitorFromPoint(point, if at_cursor { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTOPRIMARY });
        let _ = GetMonitorInfoW(monitor, &mut info);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y);
    }
    (info.rcWork, dpi as f32 / 96.0)
}

pub fn message_box(owner: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text = wide(text);
    unsafe { MessageBoxW(Some(owner), PCWSTR(text.as_ptr()), w!("PodBridge"), style) }
}

// ---------------------------------------------------------------- start with Windows

pub fn auto_start() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

pub fn set_auto_start(enable: bool) {
    unsafe {
        if !enable {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        } else if let Ok(exe) = env::current_exe() {
            let command = wide(&format!("\"{}\"", exe.display()));
            let bytes = (command.len() * 2) as u32;
            let _ =
                RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, REG_SZ.0, Some(command.as_ptr().cast()), bytes);
        }
    }
}

// ---------------------------------------------------------------- Start menu

fn shortcut() -> PathBuf {
    PathBuf::from(env::var_os("APPDATA").unwrap_or_default())
        .join(r"Microsoft\Windows\Start Menu\Programs\PodBridge.lnk")
}

pub fn create_shortcut(description: &str) {
    let create = || -> Result<()> {
        let target = wide(&env::current_exe()?.to_string_lossy());
        let (description, path) = (wide(description), wide(&shortcut().to_string_lossy()));
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(PCWSTR(target.as_ptr()))?;
            link.SetDescription(PCWSTR(description.as_ptr()))?;
            link.cast::<IPersistFile>()?.Save(PCWSTR(path.as_ptr()), true)
        }
    };
    if let Err(e) = create() {
        log!("Start menu shortcut: {e}");
    }
}

/// Removes the autostart entry, the shortcut, the settings and the log. The app must not be running any more: stopping a
/// stream saves the settings, which would bring the folder right back.
pub fn remove_traces() {
    set_auto_start(false);
    for result in [fs::remove_file(shortcut()), fs::remove_dir_all(settings::folder())] {
        if let Err(e) = result
            && e.kind() != io::ErrorKind::NotFound
        {
            log!("Uninstall: {e}");
        }
    }
}
