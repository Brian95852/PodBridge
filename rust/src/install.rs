//! What the installer (installer/Package.wxs, rust/setup) needs from the app. It runs the installed exe with the
//! arguments below.

use crate::ui::shell;
use crate::{driver, firewall, log, status};
use std::process::Command;
use std::time::Duration;
use std::{env, io};
use windows_registry::CURRENT_USER;

/// Closes the running app before its exe is replaced or removed.
pub const QUIT_ARGUMENT: &str = "--quit";
/// Closes the app and removes everything it has set up for itself.
pub const CLEAN_UP_ARGUMENT: &str = "--clean-up";
/// First start, right after installing: shows the panel.
pub const INSTALLED_ARGUMENT: &str = "--installed";

const KEY: &str = r"Software\PodBridge";
const QUIT_TIMEOUT: Duration = Duration::from_secs(10);

/// This exe in the form that is compared; Windows paths ignore case.
pub fn own_path() -> io::Result<String> {
    Ok(env::current_exe()?.to_string_lossy().to_lowercase())
}

/// The product code if this exe was put here by the installer. A copy started from elsewhere is not "installed".
fn product_code() -> Option<String> {
    let key = CURRENT_USER.open(KEY).ok()?;
    let installed = key.get_string("Exe").ok()?;
    if installed.to_lowercase() == own_path().ok()? { key.get_string("ProductCode").ok() } else { None }
}

/// Lets Windows uninstall the app. False if it was not installed with the installer.
pub fn start_uninstaller() -> bool {
    product_code().is_some_and(|code| Command::new("msiexec.exe").args(["/x", &code]).spawn().is_ok())
}

/// Starting with Windows may still be set up for an older copy of PodBridge; the installed one takes over.
pub fn adopt_auto_start() {
    if product_code().is_some() && shell::auto_start() {
        shell::set_auto_start(true);
    }
}

/// After an update the exe is newer than what the setup program remembers; it compares versions before it installs.
pub fn record_version() {
    if product_code().is_some()
        && let Ok(key) = CURRENT_USER.create(KEY)
    {
        let _ = key.set_string("Version", env!("CARGO_PKG_VERSION"));
    }
}

/// Closes this exe's running instance, which also gives the HomePod and the speakers back. Other copies are left alone.
pub fn quit_running() {
    if let Ok(own) = own_path() {
        status::ask_to_quit(status::DEFAULT_PORT, &own, QUIT_TIMEOUT);
    }
}

pub fn clean_up() {
    quit_running();
    if (firewall::exists() || driver::is_ours())
        && let Err(e) = firewall::request_removal()
    {
        log!("Could not remove the firewall rule and driver: {e}");
    }
    shell::remove_traces();
}
