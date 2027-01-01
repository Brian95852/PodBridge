//! Finds _airplay._tcp services with one-shot mDNS queries. The query is sent from a random source port, so devices
//! reply to that port directly and there is no need to share port 5353.

use crate::sync::{Cancel, lock};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

const SERVICE_NAME: &str = "_airplay._tcp.local";
const MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
const QUERY_INTERVAL: Duration = Duration::from_millis(800);

/// Which part of the stereo signal a HomePod plays. Left and Right send that channel to both of the HomePod's
/// channels, so one HomePod per side makes a stereo pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelMode {
    Stereo,
    Left,
    Right,
}

/// A HomePod in a group and the part of the signal it plays.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamMember {
    pub device: AirPlayDevice,
    pub channel: ChannelMode,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct AirPlayDevice {
    pub id: String,
    pub name: String,
    pub model: String,
    /// Number of the housing's color ("c").
    pub color: Option<String>,
    pub address: String,
    pub port: u16,
    /// Stereo pair made in the Home app: both HomePods advertise the same "tsid" (tight sync ID).
    pub pair_id: Option<String>,
    /// The pair's name from the Home app ("gpn").
    pub pair_name: Option<String>,
    /// Status flag bit 13, TightSyncIsGroupLeader.
    pub pair_leader: bool,
    /// Filled on a list entry that stands for several HomePods (a stereo pair); not saved.
    #[serde(skip)]
    pub members: Vec<StreamMember>,
}

impl AirPlayDevice {
    pub fn is_home_pod(&self) -> bool {
        self.model.starts_with("AudioAccessory")
    }

    pub fn is_group(&self) -> bool {
        self.members.len() > 1
    }
}

/// Searches every network interface for `duration`, sorted by name. Stops early once all `wanted` IDs have answered;
/// without any, it searches the whole time.
pub fn browse(duration: Duration, wanted: &[&str], cancel: &Cancel) -> Vec<AirPlayDevice> {
    let addresses: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| if let IpAddr::V4(v4) = i.ip() { Some(v4) } else { None })
        .collect();
    let found = Mutex::new(BTreeMap::new());
    thread::scope(|scope| {
        for address in addresses {
            let found = &found;
            // An interface that is down or has no multicast fails here and is skipped.
            scope.spawn(move || browse_interface(address, duration, wanted, cancel, found));
        }
    });
    let mut devices: Vec<AirPlayDevice> = found.into_inner().unwrap_or_default().into_values().collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name));
    devices
}

fn browse_interface(
    local: Ipv4Addr,
    duration: Duration,
    wanted: &[&str],
    cancel: &Cancel,
    found: &Mutex<BTreeMap<String, AirPlayDevice>>,
) -> std::io::Result<()> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind(&SocketAddrV4::new(local, 0).into())?;
    SockRef::from(&socket).set_multicast_if_v4(&local)?;
    socket.set_multicast_ttl_v4(255)?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;

    let query = build_query();
    let until = Instant::now() + duration;
    let mut next_query = Instant::now();
    let mut buffer = [0; 9000];
    let complete = || !wanted.is_empty() && wanted.iter().all(|id| lock(found).contains_key(*id));
    while Instant::now() < until && !cancel.is_cancelled() && !complete() {
        if Instant::now() >= next_query {
            let _ = socket.send_to(&query, MULTICAST);
            next_query += QUERY_INTERVAL;
        }
        if let Ok((length, _)) = socket.recv_from(&mut buffer) {
            for device in parse(&buffer[..length]) {
                lock(found).insert(device.id.clone(), device);
            }
        }
    }
    Ok(())
}

fn build_query() -> Vec<u8> {
    let mut query = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in SERVICE_NAME.split('.') {
        query.push(label.len() as u8);
        query.extend(label.as_bytes());
    }
    query.extend([0, 0, 12, 0, 1]); // end of name, PTR, IN
    query
}

#[derive(Default)]
struct Records {
    instances: Vec<String>,
    services: HashMap<String, (u16, String)>,
    texts: HashMap<String, HashMap<String, String>>,
    hosts: HashMap<String, Ipv4Addr>,
}

/// Collects every record in the reply (additional records included) and returns the complete devices.
fn parse(message: &[u8]) -> Vec<AirPlayDevice> {
    let mut records = Records::default();
    // Malformed packet: keep what was parsed so far.
    let _ = read_records(message, &mut records);

    let mut devices = Vec::new();
    for instance in &records.instances {
        // Names are compared without case, as DNS does.
        let key = instance.to_ascii_lowercase();
        let Some((port, target)) = records.services.get(&key) else { continue };
        let Some(address) = records.hosts.get(target) else { continue };
        let property =
            |name: &str| records.texts.get(&key).and_then(|t| t.get(name)).filter(|v| !v.trim().is_empty()).cloned();
        let flags = property("flags").map_or(0, |v| {
            let hex = v.trim_start_matches("0x").trim_start_matches("0X");
            u64::from_str_radix(hex, 16).unwrap_or(0)
        });
        let Some(name) = instance.len().checked_sub(SERVICE_NAME.len() + 1).and_then(|end| instance.get(..end)) else {
            continue;
        };
        devices.push(AirPlayDevice {
            id: property("deviceid").unwrap_or_else(|| instance.clone()),
            name: name.to_owned(),
            model: property("model").unwrap_or_default(),
            color: property("c"),
            address: address.to_string(),
            port: *port,
            pair_id: property("tsid"),
            pair_name: property("gpn"),
            pair_leader: flags & 1 << 13 != 0,
            members: Vec::new(),
        });
    }
    devices
}

fn read_u16(message: &[u8], pos: usize) -> Option<usize> {
    Some(u16::from_be_bytes(*message.get(pos..)?.first_chunk()?) as usize)
}

fn read_records(message: &[u8], out: &mut Records) -> Option<()> {
    let questions = read_u16(message, 4)?;
    let records = read_u16(message, 6)? + read_u16(message, 8)? + read_u16(message, 10)?;
    let mut pos = 12;
    for _ in 0..questions {
        pos = read_name(message, pos)?.1 + 4;
    }
    for _ in 0..records {
        let (name, header) = read_name(message, pos)?;
        let key = name.to_ascii_lowercase();
        let kind = read_u16(message, header)?;
        let length = read_u16(message, header + 8)?;
        let start = header + 10;
        let data = message.get(start..start + length)?;
        match kind {
            12 if key == SERVICE_NAME => out.instances.push(read_name(message, start)?.0),
            33 => {
                let port = read_u16(message, start + 4)? as u16;
                out.services.insert(key, (port, read_name(message, start + 6)?.0.to_ascii_lowercase()));
            }
            16 => {
                out.texts.insert(key, parse_txt(data));
            }
            1 => {
                if let Ok(octets) = <[u8; 4]>::try_from(data) {
                    out.hosts.insert(key, octets.into());
                }
            }
            _ => {}
        }
        pos = start + length;
    }
    Some(())
}

fn parse_txt(mut data: &[u8]) -> HashMap<String, String> {
    let mut result = HashMap::new();
    while let [length, rest @ ..] = data {
        let Some((entry, rest)) = rest.split_at_checked(*length as usize) else { break };
        if let Some((key, value)) = String::from_utf8_lossy(entry).split_once('=') {
            result.insert(key.to_ascii_lowercase(), value.to_owned());
        }
        data = rest;
    }
    result
}

/// The name at `pos` and the position after it.
fn read_name(message: &[u8], pos: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let (mut cursor, mut end) = (pos, None);
    for _ in 0..128 {
        let length = *message.get(cursor)? as usize;
        if length == 0 {
            return Some((labels.join("."), end.unwrap_or(cursor + 1)));
        }
        if length & 0xC0 == 0xC0 {
            end.get_or_insert(cursor + 2);
            cursor = (length & 0x3F) << 8 | *message.get(cursor + 1)? as usize;
        } else {
            labels.push(String::from_utf8_lossy(message.get(cursor + 1..cursor + 1 + length)?).into_owned());
            cursor += length + 1;
        }
    }
    None // a loop of pointers
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(name: &str) -> Vec<u8> {
        let mut out: Vec<u8> = name.split('.').flat_map(|l| [&[l.len() as u8], l.as_bytes()].concat()).collect();
        out.push(0);
        out
    }

    fn record(owner: &[u8], kind: u8, data: &[u8]) -> Vec<u8> {
        [owner, &[0, kind, 0, 1, 0, 0, 0, 120, 0, data.len() as u8], data].concat()
    }

    fn reply() -> Vec<u8> {
        let txt: Vec<u8> = [
            "deviceid=AA:BB:CC:DD:EE:01",
            "model=AudioAccessory5,1",
            "tsid=7D2A0F2E-1111-4E5A-9C3B-000000000001",
            "gpn=Living Room",
            "flags=0x2000",
        ]
        .iter()
        .flat_map(|e| [&[e.len() as u8], e.as_bytes()].concat())
        .collect();
        // The instance name points back at the service name at offset 12, as real replies do.
        let instance = [&[13u8], "Café Speaker".as_bytes(), &[0xC0, 12]].concat();
        let mut message = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
        message.extend(record(&name(SERVICE_NAME), 12, &instance));
        message.extend(record(&instance, 33, &[&[0, 0, 0, 0, 0x1B, 0x58], &name("pod.local")[..]].concat()));
        message.extend(record(&instance, 16, &txt));
        message.extend(record(&name("POD.local"), 1, &[192, 168, 1, 50]));
        message
    }

    #[test]
    fn parses_reply() {
        let devices = parse(&reply());
        assert_eq!(devices.len(), 1);
        let d = &devices[0];
        assert_eq!((d.name.as_str(), d.address.as_str(), d.port), ("Café Speaker", "192.168.1.50", 7000));
        assert!(d.is_home_pod() && d.pair_leader);
        assert_eq!(d.pair_id.as_deref(), Some("7D2A0F2E-1111-4E5A-9C3B-000000000001"));
        assert_eq!(d.pair_name.as_deref(), Some("Living Room"));
    }

    #[test]
    fn damaged_replies_do_not_panic() {
        let good = reply();
        for i in 0..good.len() {
            parse(&good[..i]);
            for value in [0x00, 0x3F, 0xC0, 0xFF] {
                let mut bad = good.clone();
                bad[i] = value;
                parse(&bad);
            }
        }
    }
}
