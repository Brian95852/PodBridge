//! The HomePod sends clock sync and retransmit requests to the computer over UDP. That needs an inbound rule for this
//! program only, from the local network only. The rule is added through the Windows Firewall API by an elevated copy of
//! ourselves, after UAC consent.

use crate::t;
use crate::win::wide;
use std::path::{Path, PathBuf};
use std::{env, fs};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, VARIANT_TRUE};
use windows::Win32::NetworkManagement::WindowsFirewall::*;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::core::{BSTR, HRESULT, PCWSTR, Result, w};

pub const REMOVE_ARGUMENT: &str = "--firewall-remove";

const RULE_NAME: &str = "PodBridge HomePod";
const PROTOCOL_UDP: i32 = 17;

/// Adds the rule and installs the audio driver, with one consent prompt. On failure, the reason to show the user.
pub fn request() -> std::result::Result<(), String> {
    run_elevated(crate::driver::INSTALL_ARGUMENT)
}

/// Removes the audio driver as well, so there is one consent prompt for both.
pub fn request_removal() -> std::result::Result<(), String> {
    run_elevated(REMOVE_ARGUMENT)
}

fn run_elevated(argument: &str) -> std::result::Result<(), String> {
    let result_file =
        env::temp_dir().join(format!("podbridge-fw-{:016x}.txt", u64::from_le_bytes(crate::protocol::random())));
    let result = (|| {
        let exe = wide(&own_path().map_err(|e| e.to_string())?.to_string_lossy());
        let parameters = wide(&format!("{argument} \"{}\"", result_file.display()));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            ..Default::default()
        };
        let mut code = 1;
        unsafe {
            if let Err(e) = ShellExecuteExW(&mut info) {
                return Err(if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
                    t!("The consent prompt was declined.", "Onay istemi reddedildi.", "你拒絕了系統的權限要求。")
                } else {
                    e.message()
                });
            }
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
        }
        if code == 0 { Ok(()) } else { Err(fs::read_to_string(&result_file).unwrap_or(format!("Exit code {code}"))) }
    })();
    let _ = fs::remove_file(&result_file);
    result
}

/// Runs in the elevated copy; returns the exit code.
pub fn apply_elevated(change: impl FnOnce() -> Result<()>, result_file: Option<&String>) -> i32 {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    match change() {
        Ok(()) => 0,
        Err(e) => {
            if let Some(path) = result_file {
                let _ = fs::write(Path::new(path), e.message());
            }
            1
        }
    }
}

fn own_path() -> std::io::Result<PathBuf> {
    env::current_exe()
}

fn rules() -> Result<INetFwRules> {
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_ALL)?;
        policy.Rules()
    }
}

pub fn change_rule(add: bool) -> Result<()> {
    let rules = rules()?;
    let name = BSTR::from(RULE_NAME);
    unsafe {
        // There is at most one; removing a rule that does not exist is not an error.
        let _ = rules.Remove(&name);
        if !add {
            return Ok(());
        }
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_ALL)?;
        rule.SetName(&name)?;
        rule.SetDescription(&BSTR::from("Clock sync and retransmit packets from HomePod"))?;
        rule.SetApplicationName(&BSTR::from(&*own_path()?.to_string_lossy()))?;
        rule.SetProtocol(PROTOCOL_UDP)?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetRemoteAddresses(&BSTR::from("LocalSubnet"))?;
        rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        rules.Add(&rule)
    }
}

/// True if the rule exists and is for this copy of the program.
pub fn exists() -> bool {
    let application = || unsafe { rules()?.Item(&BSTR::from(RULE_NAME))?.ApplicationName() };
    match (application(), own_path()) {
        (Ok(rule), Ok(own)) => rule.to_string().to_lowercase() == own.to_string_lossy().to_lowercase(),
        _ => false,
    }
}
