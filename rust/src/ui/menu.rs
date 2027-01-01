//! Context menus. Windows draws them, light or dark with the Windows app theme.

use crate::ui::app::Action;
use crate::win::wide;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

pub enum Item {
    Entry { label: String, checked: bool, action: Option<Action> },
    Submenu(String, Vec<Item>),
    Separator,
}

impl Item {
    pub fn new(label: String, action: Action) -> Item {
        Item::Entry { label, checked: false, action: Some(action) }
    }

    pub fn check(label: String, checked: bool, action: Action) -> Item {
        Item::Entry { label, checked, action: Some(action) }
    }

    /// Grayed out.
    pub fn disabled(label: String) -> Item {
        Item::Entry { label, checked: false, action: None }
    }
}

/// Lets menus follow the dark app theme. Windows has no documented call for this; these two entry points of uxtheme.dll
/// have been the same since Windows 10 1903 and are what other apps use. Without them menus are simply light.
pub fn follow_dark_theme() {
    const SET_PREFERRED_APP_MODE: usize = 135;
    const FLUSH_MENU_THEMES: usize = 136;
    const ALLOW_DARK: i32 = 1;
    unsafe {
        let Ok(library) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        let set = GetProcAddress(library, PCSTR(SET_PREFERRED_APP_MODE as _));
        let flush = GetProcAddress(library, PCSTR(FLUSH_MENU_THEMES as _));
        if let (Some(set), Some(flush)) = (set, flush) {
            let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            set(ALLOW_DARK);
            flush();
        }
    }
}

fn build(items: Vec<Item>, actions: &mut Vec<Action>) -> HMENU {
    unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        for item in items {
            let _ = match item {
                Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None),
                Item::Submenu(label, items) => {
                    let label = wide(&label);
                    AppendMenuW(menu, MF_POPUP, build(items, actions).0 as usize, PCWSTR(label.as_ptr()))
                }
                Item::Entry { label, checked, action } => {
                    // "&" would mark a shortcut letter; device names may contain it.
                    let label = wide(&label.replace('&', "&&"));
                    let mut flags = if checked { MF_CHECKED } else { MF_UNCHECKED };
                    match action {
                        Some(action) => actions.push(action),
                        None => flags |= MF_GRAYED,
                    }
                    AppendMenuW(menu, flags, actions.len(), PCWSTR(label.as_ptr()))
                }
            };
        }
        menu
    }
}

/// Shows a menu and returns what was picked. Runs its own message loop until then.
pub fn show(owner: HWND, x: i32, y: i32, items: Vec<Item>) -> Option<Action> {
    let mut actions = Vec::new();
    unsafe {
        let menu = build(items, &mut actions);
        // Needed for the menu to close when the user clicks elsewhere.
        let _ = SetForegroundWindow(owner);
        let picked = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0, x, y, owner, None).0;
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        (picked > 0).then(|| actions.swap_remove(picked as usize - 1))
    }
}
