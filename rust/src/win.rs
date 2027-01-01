//! Small helpers for calling Windows.

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::core::{PCWSTR, PWSTR};

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A list with one entry, in the form of a REG_MULTI_SZ.
pub fn multi_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0, 0]).collect()
}

/// Copies text into a fixed-size, zero-terminated field, cutting it if needed.
pub fn copy_wide(text: &str, field: &mut [u16]) {
    field.fill(0);
    let room = field.len() - 1;
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > room {
            break;
        }
        used += c.encode_utf16(&mut field[used..]).len();
    }
}

/// A DWORD under HKEY_CURRENT_USER.
pub fn registry_dword(key: &str, value: &str) -> Option<u32> {
    let (key, value) = (wide(key), wide(value));
    let (mut data, mut size) = (0u32, 4u32);
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&mut size),
        )
    };
    (status == ERROR_SUCCESS).then_some(data)
}

/// For the command-line tools, where any error ends the command.
pub type AnyResult<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub fn process_name(id: u32) -> String {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) else { return "?".into() };
        let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buffer.as_mut_ptr()), &mut length);
        let _ = CloseHandle(process);
        if found.is_err() {
            return "?".into();
        }
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    path.rsplit('\\').next().unwrap_or("?").to_owned()
}
