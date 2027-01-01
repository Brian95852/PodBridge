//! Installs the audio driver that lets HomePods appear as Windows speakers (see `audio/speakers.rs`): the kernel driver
//! of Synchronous Audio Router, signed by Microsoft and shipped unchanged inside this exe. Installing and removing run
//! in an elevated copy of ourselves (see `firewall.rs`).

use crate::win::{multi_wide, wide};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::{env, fs, io};
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::core::{GUID, PCWSTR, Result, w};
use windows_registry::LOCAL_MACHINE;

pub const INSTALL_ARGUMENT: &str = "--driver-install";

const INF: &str = "SynchronousAudioRouter.inf";
const FILES: [(&str, &[u8]); 3] = [
    (INF, include_bytes!("../driver/SynchronousAudioRouter.inf")),
    ("SynchronousAudioRouter.cat", include_bytes!("../driver/SynchronousAudioRouter.cat")),
    ("SynchronousAudioRouter.sys", include_bytes!("../driver/SynchronousAudioRouter.sys")),
];
const HARDWARE_ID: &str = r"SW\{0BCFFA5C-E754-48CF-A783-A64C0DC0BB2C}";
/// Our own name for the device, so that one installed by Synchronous Audio Router itself is never removed.
const INSTANCE: &str = r"ROOT\PODBRIDGE\0000";
/// PodBridge runs without administrator rights and has to open the device.
const ACCESS: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;AU)";
const CONTROL_INTERFACE: GUID = GUID::from_u128(0xc16e8d6c_c4cc_4c76_b11c_79b8414ea968);

/// The path to open the driver with; None if it is not installed.
pub fn control_path() -> Option<String> {
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    let mut length = 0;
    let buffer = unsafe {
        if CM_Get_Device_Interface_List_SizeW(&mut length, &CONTROL_INTERFACE, None, flags) != CR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; length as usize];
        if CM_Get_Device_Interface_ListW(&CONTROL_INTERFACE, None, &mut buffer, flags) != CR_SUCCESS {
            return None;
        }
        buffer
    };
    let first = buffer.split(|&c| c == 0).next().filter(|path| !path.is_empty())?;
    Some(String::from_utf16_lossy(first))
}

/// Elevated. If the driver is there already, only the device's name is set again.
pub fn install() -> Result<()> {
    if control_path().is_some() {
        return if is_ours() { set_up_device() } else { Ok(()) };
    }
    // Not in the user's own temporary folder, where other programs could exchange the files.
    let name = format!("podbridge-{:016x}", u64::from_le_bytes(crate::protocol::random()));
    let folder = windows_folder().join("Temp").join(name);
    let result = write_files(&folder).map_err(Into::into).and_then(|()| {
        set_up_device()?;
        let (id, inf) = (wide(HARDWARE_ID), wide(&folder.join(INF).to_string_lossy()));
        let none = UPDATEDRIVERFORPLUGANDPLAYDEVICES_FLAGS(0);
        unsafe { UpdateDriverForPlugAndPlayDevicesW(None, PCWSTR(id.as_ptr()), PCWSTR(inf.as_ptr()), none, None)? };
        // Installing the driver clears the name.
        set_up_device()
    });
    let _ = fs::remove_dir_all(&folder);
    if result.is_err() {
        remove();
    }
    result
}

fn write_files(folder: &PathBuf) -> io::Result<()> {
    fs::create_dir(folder)?;
    FILES.iter().try_for_each(|(name, bytes)| fs::write(folder.join(name), bytes))
}

/// A device without hardware, for Windows to load the driver for. Its name is what Windows shows in brackets behind the
/// name of every speaker; without one that would be the driver's.
fn set_up_device() -> Result<()> {
    let instance = wide(INSTANCE);
    let name = PCWSTR(instance.as_ptr());
    let bytes = |text: Vec<u16>| text.iter().flat_map(|c| c.to_le_bytes()).collect::<Vec<u8>>();
    unsafe {
        let set = SetupDiCreateDeviceInfoList(Some(&GUID_DEVCLASS_MEDIA), None)?;
        let result = (|| {
            let mut device = SP_DEVINFO_DATA { cbSize: size_of::<SP_DEVINFO_DATA>() as u32, ..Default::default() };
            if is_ours() {
                SetupDiOpenDeviceInfoW(set, name, None, 0, Some(&mut device))?;
            } else {
                let (class, flags) = (&GUID_DEVCLASS_MEDIA, SETUP_DI_DEVICE_CREATION_FLAGS(0));
                SetupDiCreateDeviceInfoW(set, name, class, w!("PodBridge"), None, flags, Some(&mut device))?;
                for (property, value) in
                    [(SPDRP_HARDWAREID, multi_wide(HARDWARE_ID)), (SPDRP_SECURITY_SDS, wide(ACCESS))]
                {
                    SetupDiSetDeviceRegistryPropertyW(set, &mut device, property, Some(&bytes(value)))?;
                }
                SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set, Some(&device))?;
            }
            SetupDiSetDeviceRegistryPropertyW(set, &mut device, SPDRP_FRIENDLYNAME, Some(&bytes(wide("PodBridge"))))
        })();
        let _ = SetupDiDestroyDeviceInfoList(set);
        result
    }
}

/// True if PodBridge has created the device.
pub fn is_ours() -> bool {
    LOCAL_MACHINE.open(format!(r"SYSTEM\CurrentControlSet\Enum\{INSTANCE}")).is_ok()
}

/// Elevated. Removes the device and then the driver; Windows keeps the driver if another device still uses it.
pub fn remove() {
    if !is_ours() {
        return;
    }
    let package = || {
        let device = LOCAL_MACHINE.open(format!(r"SYSTEM\CurrentControlSet\Enum\{INSTANCE}")).ok()?;
        let class = format!(r"SYSTEM\CurrentControlSet\Control\Class\{}", device.get_string("Driver").ok()?);
        LOCAL_MACHINE.open(class).ok()?.get_string("InfPath").ok()
    };
    let package = package();
    let pnputil = |arguments: [&str; 2]| {
        let exe = windows_folder().join(r"System32\pnputil.exe");
        let _ = Command::new(exe).args(arguments).creation_flags(CREATE_NO_WINDOW.0).status();
    };
    pnputil(["/remove-device", INSTANCE]);
    if let Some(package) = package {
        pnputil(["/delete-driver", &package]);
    }
}

fn windows_folder() -> PathBuf {
    env::var_os("SystemRoot").map_or(r"C:\Windows".into(), PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line-ending conversion or a mixed-up version would make Windows refuse the driver.
    #[test]
    fn driver_files_are_unchanged() {
        use sha2::{Digest, Sha256};
        let hashes = FILES.map(|(_, bytes)| format!("{:x}", Sha256::digest(bytes)));
        assert_eq!(
            hashes,
            [
                "78173057586044e033d022faf2d539b7c92d94cb57f3ced7ce386a20c167c454",
                "50c4f6278c532d116375139e9ebf0c71a711fb514c78cf5b1fab26dcd6d5330a",
                "68ca9444fa0094180f36b19338d3878e12c82ad87125fac83eee6476bec7c971"
            ]
        );
    }
}
