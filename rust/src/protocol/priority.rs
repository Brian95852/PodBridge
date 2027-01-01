//! Asks Windows to prioritize the stream's packets. Both measures are best effort: if Windows refuses, streaming works
//! as before. Nothing here outlives the session.

use crate::protocol::session::Logger;
use std::net::{SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{GetLastError, HANDLE};
use windows::Win32::NetworkManagement::QoS::*;
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Networking::WinSock::{AF_INET, IN_ADDR, SOCKADDR, SOCKADDR_IN, SOCKET};

/// Tags a socket's packets to one destination with a traffic class. On Wi-Fi this maps to the WMM video or voice
/// queue, which the access point serves before ordinary traffic, so audio waits less and is dropped less.
pub struct QosFlows {
    handle: HANDLE,
    log: Logger,
    logged_failure: AtomicBool,
}

// The qWAVE handle may be used from any thread.
unsafe impl Send for QosFlows {}
unsafe impl Sync for QosFlows {}

impl QosFlows {
    pub fn new(log: Logger) -> Option<QosFlows> {
        let mut handle = HANDLE::default();
        let version = QOS_VERSION { MajorVersion: 1, MinorVersion: 0 };
        if !unsafe { QOSCreateHandle(&version, &mut handle) }.as_bool() {
            log(&format!("QoS unavailable (error {})", unsafe { GetLastError() }.0));
            return None;
        }
        Some(QosFlows { handle, log, logged_failure: AtomicBool::new(false) })
    }

    pub fn add(&self, socket: &UdpSocket, destination: SocketAddrV4, traffic: QOS_TRAFFIC_TYPE) {
        let address = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: destination.port().to_be(),
            sin_addr: IN_ADDR::from(*destination.ip()),
            sin_zero: [0; 8],
        };
        let mut flow = 0;
        let added = unsafe {
            QOSAddSocketToFlow(
                self.handle,
                SOCKET(socket.as_raw_socket() as usize),
                Some(&address as *const SOCKADDR_IN as *const SOCKADDR),
                traffic,
                Some(QOS_NON_ADAPTIVE_FLOW),
                &mut flow,
            )
        };
        if !added.as_bool() {
            let error = unsafe { GetLastError() }.0;
            if !self.logged_failure.swap(true, Ordering::Relaxed) {
                (self.log)(&format!("QoS marking refused (error {error}); packets are sent unmarked"));
            }
        }
    }
}

impl Drop for QosFlows {
    fn drop(&mut self) {
        // Closing the handle removes every flow added through it.
        let _ = unsafe { QOSCloseHandle(self.handle) };
    }
}

/// While open, turns off Wi-Fi background scans and turns on the driver's media streaming mode for this process.
/// Background scans take the radio off channel every minute or so, long enough to lose a burst of audio packets.
/// Windows reverts both when the handle is closed or the process exits.
pub struct WifiStreamingMode(HANDLE);

unsafe impl Send for WifiStreamingMode {}

impl WifiStreamingMode {
    /// None if the PC has no Wi-Fi service.
    pub fn enter(log: &Logger) -> Option<WifiStreamingMode> {
        let (mut version, mut handle) = (0, HANDLE::default());
        if unsafe { WlanOpenHandle(2, None, &mut version, &mut handle) } != 0 {
            return None;
        }
        let mode = WifiStreamingMode(handle);
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
        if unsafe { WlanEnumInterfaces(handle, None, &mut list) } != 0 || list.is_null() {
            return Some(mode);
        }
        let mut tuned = false;
        unsafe {
            let first = (&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
            for i in 0..(*list).dwNumberOfItems as usize {
                let interface = &*first.add(i);
                if interface.isState != wlan_interface_state_connected {
                    continue;
                }
                for (code, value) in
                    [(wlan_intf_opcode_background_scan_enabled, 0i32), (wlan_intf_opcode_media_streaming_mode, 1)]
                {
                    let data = (&raw const value).cast();
                    tuned |= WlanSetInterface(handle, &interface.InterfaceGuid, code, 4, data, None) == 0;
                }
            }
            WlanFreeMemory(list.cast());
        }
        if tuned {
            log("Wi-Fi: background scans paused and streaming mode on while streaming");
        }
        Some(mode)
    }
}

impl Drop for WifiStreamingMode {
    fn drop(&mut self) {
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::Arc;

    /// Windows may refuse both (no Wi-Fi, loopback destination); what matters is that the native calls are declared
    /// correctly and never crash the streaming code.
    #[test]
    fn native_calls() {
        let log: Logger = Arc::new(|line| println!("{line}"));
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        if let Some(qos) = QosFlows::new(log.clone()) {
            qos.add(&socket, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9), QOSTrafficTypeAudioVideo);
            qos.add(&socket, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9), QOSTrafficTypeVoice);
        }
        drop(WifiStreamingMode::enter(&log));
    }
}
