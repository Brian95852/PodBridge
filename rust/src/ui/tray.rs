//! The icon in the notification area.

use crate::ui::app::WM_TRAY;
use crate::ui::gfx::Color;
use crate::ui::glyphs;
use crate::win::copy_wide;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Badge {
    Idle,
    Active,
    Warn,
}

pub struct Tray {
    owner: HWND,
    icon: Cell<HICON>,
    badge: Cell<Badge>,
    tip: RefCell<String>,
}

impl Tray {
    pub fn new(owner: HWND) -> Tray {
        let tray =
            Tray { owner, icon: Cell::default(), badge: Cell::new(Badge::Idle), tip: RefCell::new("PodBridge".into()) };
        tray.redraw();
        tray.add();
        tray
    }

    fn notify(&self, message: NOTIFY_ICON_MESSAGE, change: impl FnOnce(&mut NOTIFYICONDATAW)) {
        let mut data = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.owner,
            uID: 1,
            ..Default::default()
        };
        change(&mut data);
        let _ = unsafe { Shell_NotifyIconW(message, &data) };
    }

    fn describe(&self, data: &mut NOTIFYICONDATAW) {
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = self.icon.get();
        copy_wide(&self.tip.borrow(), &mut data.szTip);
    }

    /// Also needed when Explorer restarts, which forgets all icons.
    pub fn add(&self) {
        self.notify(NIM_ADD, |data| self.describe(data));
    }

    pub fn update(&self, badge: Badge, tip: String) {
        if badge == self.badge.get() && tip == *self.tip.borrow() {
            return;
        }
        self.badge.set(badge);
        self.tip.replace(tip);
        self.redraw();
        self.notify(NIM_MODIFY, |data| self.describe(data));
    }

    /// The ring around the status dot has the color of the taskbar, also when it switches between light and dark.
    pub fn theme_changed(&self) {
        self.redraw();
        self.notify(NIM_MODIFY, |data| self.describe(data));
    }

    fn redraw(&self) {
        let color = match self.badge.get() {
            Badge::Idle => None,
            Badge::Active => Some(Color(0x4CC2FF)),
            Badge::Warn => Some(Color(0xFFB900)),
        };
        let old = self.icon.replace(glyphs::tray_icon(color));
        let _ = unsafe { DestroyIcon(old) };
    }

    pub fn balloon(&self, title: &str, text: &str, warning: bool) {
        self.notify(NIM_MODIFY, |data| {
            data.uFlags = NIF_INFO;
            data.dwInfoFlags = if warning { NIIF_WARNING } else { NIIF_INFO };
            copy_wide(title, &mut data.szInfoTitle);
            copy_wide(text, &mut data.szInfo);
        });
    }

    pub fn remove(&self) {
        self.notify(NIM_DELETE, |_| {});
    }
}
