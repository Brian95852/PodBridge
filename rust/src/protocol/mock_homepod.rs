//! A HomePod for tests: speaks the receiving side of everything the session uses, on 127.0.0.1, and keeps what it
//! was sent. It is strict where a real one is known to be: it syncs its clock before it answers SETUP.

use crate::protocol::bplist::{self, Value};
use crate::protocol::frames::{Opener, Sealer, TAG_SIZE};
use crate::protocol::session::{FRAMES_PER_PACKET, Message, PACKET_SIZE};
use crate::protocol::srp::SrpServer;
use crate::protocol::{alac, tlv8};
use crate::sync::lock;
use chacha20poly1305::{AeadInPlace, ChaCha20Poly1305, KeyInit, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha512;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, UdpSocket};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Clone)]
pub struct AudioPacket {
    pub first: bool,
    pub sequence: u16,
    pub timestamp: u32,
    pub samples: Vec<i16>,
}

pub struct Sync {
    pub first: bool,
    pub now: u32,
    pub ntp: u64,
    pub latest: u32,
}

#[derive(Default)]
pub struct Recorded {
    pub requests: Vec<String>,
    pub session_setup: Option<Value>,
    pub stream_setup: Option<Value>,
    pub audio: Vec<AudioPacket>,
    pub resent: Vec<AudioPacket>,
    pub syncs: Vec<Sync>,
    pub timing_replies: Vec<Vec<u8>>,
    pub event_replies: Vec<String>,
    pub volume_db: f64,
}

#[derive(Clone, Copy, Default)]
pub struct Behavior {
    /// Refuse pairing with this status code.
    pub refuse: Option<u16>,
}

#[derive(Clone)]
pub struct MockHomePod {
    pub port: u16,
    pub recorded: Arc<Mutex<Recorded>>,
    connection: Arc<Mutex<Option<TcpStream>>>,
}

fn derive(secret: &[u8], salt: &str, info: &str) -> [u8; 32] {
    let mut key = [0; 32];
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret).expand(info.as_bytes(), &mut key).unwrap();
    key
}

fn udp() -> UdpSocket {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    socket
}

fn port_in(value: &Value, key: &str) -> u16 {
    value.get(key).and_then(Value::as_int).unwrap() as u16
}

impl MockHomePod {
    /// Port 0 picks a free one.
    pub fn start(port: u16, behavior: Behavior) -> MockHomePod {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
        let pod = MockHomePod {
            port: listener.local_addr().unwrap().port(),
            recorded: Arc::new(Mutex::new(Recorded { volume_db: -18.0, ..Default::default() })),
            connection: Arc::default(),
        };
        let server = pod.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                *lock(&server.connection) = Some(stream.try_clone().unwrap());
                let server = server.clone();
                thread::spawn(move || server.serve(stream, behavior));
            }
        });
        pod
    }

    /// What happens when another device takes the HomePod over.
    pub fn hang_up(&self) {
        if let Some(stream) = lock(&self.connection).take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn wait_until(&self, what: &str, condition: impl Fn(&Recorded) -> bool) {
        for _ in 0..1000 {
            if condition(&lock(&self.recorded)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for: {what}");
    }

    fn serve(&self, mut stream: TcpStream, behavior: Behavior) {
        let srp = SrpServer::new("3939");
        let mut ciphers: Option<(Sealer, Opener)> = None;
        let mut secret = [0; 64];
        let (mut buffer, mut plain) = ([0; 16384], Vec::new());
        loop {
            let Ok(length @ 1..) = stream.read(&mut buffer) else { return };
            match &mut ciphers {
                Some((_, opener)) => plain.extend(opener.open(&buffer[..length]).expect("encrypted request")),
                None => plain.extend(&buffer[..length]),
            }
            while let Some(request) = Message::take(&mut plain) {
                let method = request.first_line.split(' ').next().unwrap().to_owned();
                let path = request.first_line.split(' ').nth(1).unwrap().to_owned();
                lock(&self.recorded).requests.push(if method == "POST" || method == "GET" {
                    path.clone()
                } else {
                    method.clone()
                });
                let mut code = 200;
                let mut new_ciphers = None;
                let body = match (method.as_str(), path.as_str()) {
                    ("POST", "/pair-setup") if behavior.refuse.is_some() => {
                        code = behavior.refuse.unwrap();
                        vec![]
                    }
                    ("POST", "/pair-setup") => {
                        let fields = tlv8::decode(&request.body);
                        match fields[&tlv8::STATE][0] {
                            1 => {
                                assert_eq!(fields[&tlv8::FLAGS], [0x10], "transient pairing");
                                tlv8::encode(&[
                                    (tlv8::STATE, &[2]),
                                    (tlv8::SALT, &srp.salt),
                                    (tlv8::PUBLIC_KEY, &srp.public_key()),
                                ])
                            }
                            _ => match srp.finish(&fields[&tlv8::PUBLIC_KEY], &fields[&tlv8::PROOF]) {
                                Some((key, proof)) => {
                                    secret = key;
                                    let control = |info| derive(&key, "Control-Salt", info);
                                    new_ciphers = Some((
                                        Sealer::new(&control("Control-Read-Encryption-Key")),
                                        Opener::new(&control("Control-Write-Encryption-Key")),
                                    ));
                                    tlv8::encode(&[(tlv8::STATE, &[4]), (tlv8::PROOF, &proof)])
                                }
                                None => tlv8::encode(&[(tlv8::STATE, &[4]), (tlv8::ERROR, &[2])]),
                            },
                        }
                    }
                    ("SETUP", _) => {
                        let plist = bplist::decode(&request.body).unwrap();
                        if plist.get("streams").is_some() {
                            self.setup_stream(plist)
                        } else {
                            self.setup_session(plist, &secret)
                        }
                    }
                    ("SET_PARAMETER", _) => {
                        let text = String::from_utf8(request.body).unwrap();
                        lock(&self.recorded).volume_db = text.strip_prefix("volume: ").unwrap().parse().unwrap();
                        vec![]
                    }
                    ("GET_PARAMETER", _) => format!("volume: {:.6}\r\n", lock(&self.recorded).volume_db).into_bytes(),
                    _ => vec![],
                };
                let cseq = request.cseq.unwrap();
                let mut reply = format!("RTSP/1.0 {code} OK\r\nCSeq: {cseq}\r\nContent-Length: {}\r\n\r\n", body.len())
                    .into_bytes();
                reply.extend(body);
                if let Some((sealer, _)) = &mut ciphers {
                    reply = sealer.seal(&reply);
                }
                if stream.write_all(&reply).is_err() {
                    return;
                }
                if new_ciphers.is_some() {
                    ciphers = new_ciphers;
                }
            }
        }
    }

    fn setup_session(&self, plist: Value, secret: &[u8; 64]) -> Vec<u8> {
        // Clock sync first; a real HomePod does not answer SETUP without it.
        let timing = udp();
        let mut request = [0u8; 32];
        request[..4].copy_from_slice(&[0x80, 0xD2, 0, 7]);
        request[24..].copy_from_slice(&0x0123_4567_89AB_CDEFu64.to_be_bytes());
        timing.send_to(&request, (Ipv4Addr::LOCALHOST, port_in(&plist, "timingPort"))).unwrap();
        let mut reply = [0; 64];
        let length = timing.recv(&mut reply).expect("timing reply");
        lock(&self.recorded).timing_replies.push(reply[..length].to_vec());
        lock(&self.recorded).session_setup = Some(plist);

        let events = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = events.local_addr().unwrap().port();
        let event = |info| derive(secret, "Events-Salt", info);
        let mut sealer = Sealer::new(&event("Events-Write-Encryption-Key"));
        let mut opener = Opener::new(&event("Events-Read-Encryption-Key"));
        let pod = self.clone();
        thread::spawn(move || {
            let (mut stream, _) = events.accept().unwrap();
            let command = b"POST /command RTSP/1.0\r\nCSeq: 5\r\nContent-Length: 4\r\n\r\nbody";
            stream.write_all(&sealer.seal(command)).unwrap();
            let mut buffer = [0; 1024];
            while let Ok(length @ 1..) = stream.read(&mut buffer) {
                let reply = opener.open(&buffer[..length]).expect("encrypted event reply");
                lock(&pod.recorded).event_replies.push(String::from_utf8(reply).unwrap());
            }
        });
        bplist::encode(&Value::dict([("eventPort", i64::from(port).into()), ("timingPort", 0.into())]))
    }

    fn setup_stream(&self, plist: Value) -> Vec<u8> {
        let stream = plist.get("streams").and_then(Value::first).unwrap();
        let Some(Value::Data(key)) = stream.get("shk") else { panic!("no audio key") };
        let cipher = ChaCha20Poly1305::new_from_slice(key).unwrap();
        let sender_control = port_in(stream, "controlPort");
        let (data, control) = (udp(), udp());
        let reply = Value::dict([
            ("dataPort", i64::from(data.local_addr().unwrap().port()).into()),
            ("controlPort", i64::from(control.local_addr().unwrap().port()).into()),
            ("arrivalToRenderLatencyMs", 70.into()),
        ]);
        lock(&self.recorded).stream_setup = Some(plist);

        let (pod, audio_cipher, ask) = (self.clone(), cipher.clone(), control.try_clone().unwrap());
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(length) = data.recv(&mut buffer) {
                let packet = open_packet(&audio_cipher, &buffer[..length]);
                let mut recorded = lock(&pod.recorded);
                recorded.audio.push(packet);
                if recorded.audio.len() == 20 {
                    // Pretend packets 10 to 12 got lost.
                    let mut request = [0x80, 0xD5, 0, 1, 0, 0, 0, 3];
                    request[4..6].copy_from_slice(&recorded.audio[10].sequence.to_be_bytes());
                    ask.send_to(&request, (Ipv4Addr::LOCALHOST, sender_control)).unwrap();
                }
            }
        });
        let pod = self.clone();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(length) = control.recv(&mut buffer) {
                let word = |at: usize| u32::from_be_bytes(buffer[at..at + 4].try_into().unwrap());
                let mut recorded = lock(&pod.recorded);
                match buffer[1] & 0x7F {
                    0x54 => recorded.syncs.push(Sync {
                        first: buffer[0] == 0x90,
                        now: word(4),
                        ntp: (word(8) as u64) << 32 | word(12) as u64,
                        latest: word(16),
                    }),
                    0x56 => recorded.resent.push(open_packet(&cipher, &buffer[4..length])),
                    other => panic!("unexpected control packet {other:#x}"),
                }
            }
        });
        bplist::encode(&Value::dict([("streams", Value::Array(vec![reply]))]))
    }
}

fn open_packet(cipher: &ChaCha20Poly1305, packet: &[u8]) -> AudioPacket {
    assert_eq!(packet.len(), PACKET_SIZE);
    let (sealed, counter) = packet.split_at(packet.len() - 8);
    let (head, tag) = sealed.split_at(sealed.len() - TAG_SIZE);
    let mut nonce = Nonce::default();
    nonce[4..].copy_from_slice(counter);
    let mut frame = head[12..].to_vec();
    cipher.decrypt_in_place_detached(&nonce, &packet[4..12], &mut frame, Tag::from_slice(tag)).expect("audio packet");
    let samples = alac::decode(&frame);
    assert_eq!(samples.len(), FRAMES_PER_PACKET * 2);
    AudioPacket {
        first: packet[1] == 0xE0,
        sequence: u16::from_be_bytes([packet[2], packet[3]]),
        timestamp: u32::from_be_bytes(packet[4..8].try_into().unwrap()),
        samples,
    }
}

mod tests {
    use super::*;
    use crate::protocol::mdns::ChannelMode;
    use crate::protocol::session::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    /// Left channel counts frames, right channel is its complement.
    #[derive(Default)]
    struct Ramp(AtomicU32);

    impl PcmSource for Ramp {
        fn read(&self, out: &mut [i16]) {
            for frame in out.as_chunks_mut().0 {
                let n = self.0.fetch_add(1, Ordering::Relaxed) as i16;
                *frame = [n, !n];
            }
        }
    }

    fn session(pod: &MockHomePod, channel: ChannelMode) -> Arc<AirPlaySession> {
        let options = SessionOptions {
            client_name: "PodBridge".into(),
            device_id: "02:11:22:33:44:55".into(),
            latency_frames: 5292,
            network_priority: false,
            channel,
        };
        AirPlaySession::new(Ipv4Addr::LOCALHOST, pod.port, options, Arc::new(|line| println!("{line}"))).unwrap()
    }

    /// Packets arrive in order, on time and on one timeline.
    pub fn check_stream(r: &Recorded, latency: u32) {
        let first = &r.audio[0];
        assert!(first.first && r.audio[1..].iter().all(|p| !p.first));
        for (i, packet) in r.audio.iter().enumerate() {
            assert_eq!(packet.sequence, first.sequence.wrapping_add(i as u16));
            assert_eq!(packet.timestamp, latency + (i * FRAMES_PER_PACKET) as u32);
        }
        assert!(r.syncs[0].first && r.syncs[0].now == 0 && r.syncs[1..].iter().all(|s| !s.first));
        for sync in &r.syncs {
            assert_eq!(sync.latest, sync.now + latency);
            let expected = (sync.now as f64 / SAMPLE_RATE as f64 * 2f64.powi(32)) as u64;
            assert!((sync.ntp - r.syncs[0].ntp).abs_diff(expected) < 8);
        }
        let timing = &r.timing_replies[0];
        assert_eq!((timing.len(), &timing[..4]), (32, &[0x80, 0xD3, 0, 7][..]));
        assert_eq!(timing[8..16], 0x0123_4567_89AB_CDEFu64.to_be_bytes());
        let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 0x83AA_7E80;
        let told = u32::from_be_bytes(timing[16..20].try_into().unwrap()) as u64;
        assert!(wall.abs_diff(told) < 120, "the sender's clock is NTP time");
        assert_eq!(r.event_replies, ["RTSP/1.0 200 OK\r\nServer: AirTunes/550.10\r\nCSeq: 5\r\n\r\n"]);

        assert_eq!(r.resent.len(), 3);
        for (i, packet) in r.resent.iter().enumerate() {
            let original = &r.audio[10 + i];
            assert_eq!((packet.sequence, &packet.samples), (original.sequence, &original.samples));
        }
    }

    #[test]
    fn streams_losslessly() {
        let pod = MockHomePod::start(0, Behavior::default());
        let s = session(&pod, ChannelMode::Stereo);
        let (closed, reason) = mpsc::channel();
        s.on_closed(move |reason, _| closed.send(reason).unwrap());
        s.connect().unwrap();
        assert_eq!(s.receiver_latency_ms(), Some(70));

        let started = Instant::now();
        s.start_streaming(Arc::new(PacketFanout::new(Arc::new(Ramp::default()))), started).unwrap();
        assert_eq!(s.volume().unwrap().map(f64::round), Some(40.0));
        s.set_volume(25.0).unwrap();
        pod.wait_until("volume", |r| r.volume_db == -22.5);
        s.set_volume(0.0).unwrap();
        pod.wait_until("mute", |r| r.volume_db == -144.0);
        pod.wait_until("feedback, sync and audio", |r| {
            r.requests.iter().any(|q| q == "/feedback") && r.syncs.len() >= 3 && r.resent.len() == 3
        });
        s.stop();
        assert_eq!(reason.recv_timeout(Duration::from_secs(2)).unwrap(), CloseReason::Local);

        let r = lock(&pod.recorded);
        let seconds = started.elapsed().as_secs_f64();
        let rate = r.audio.len() as f64 * FRAMES_PER_PACKET as f64 / seconds;
        assert!((40_000.0..44_200.0).contains(&rate), "sent at {rate:.0} frames/s");
        check_stream(&r, 5292);
        let played: Vec<i16> = r.audio.iter().flat_map(|p| &p.samples).copied().collect();
        for (i, frame) in played.as_chunks().0.iter().enumerate() {
            assert_eq!(*frame, [i as i16, !(i as i16)]);
        }
        let expected = ["/pair-setup", "/pair-setup", "/info", "SETUP", "RECORD", "SETUP"];
        assert_eq!(r.requests[..6], expected);
        assert_eq!(r.requests.last().unwrap(), "TEARDOWN");
    }

    #[test]
    fn stereo_pair_plays_the_same_moment() {
        let pods = [0, 1].map(|_| MockHomePod::start(0, Behavior::default()));
        let sessions = [session(&pods[0], ChannelMode::Left), session(&pods[1], ChannelMode::Right)];
        sessions.iter().for_each(|s| s.connect().unwrap());
        let (fanout, start) = (Arc::new(PacketFanout::new(Arc::new(Ramp::default()))), Instant::now());
        sessions.iter().for_each(|s| s.start_streaming(fanout.clone(), start).unwrap());
        pods.iter().for_each(|p| p.wait_until("audio", |r| r.audio.len() > 50));
        sessions.iter().for_each(AirPlaySession::stop);
        let (left, right) = (lock(&pods[0].recorded), lock(&pods[1].recorded));
        assert_eq!(left.syncs[0].ntp, right.syncs[0].ntp);
        for (l, r) in left.audio.iter().zip(&right.audio) {
            assert_eq!(l.timestamp, r.timestamp);
            assert!(l.samples.iter().zip(&r.samples).all(|(l, r)| *l == !*r));
        }
    }

    #[test]
    fn reports_why_it_ended() {
        let refusing = MockHomePod::start(0, Behavior { refuse: Some(470) });
        let refused = session(&refusing, ChannelMode::Stereo).connect();
        assert!(matches!(refused, Err(SessionError::PairingRejected(text)) if text.contains("470")));

        let pod = MockHomePod::start(0, Behavior::default());
        let s = session(&pod, ChannelMode::Stereo);
        let (closed, reason) = mpsc::channel();
        s.on_closed(move |reason, _| closed.send(reason).unwrap());
        s.connect().unwrap();
        s.start_streaming(Arc::new(PacketFanout::new(Arc::new(Ramp::default()))), Instant::now()).unwrap();
        pod.wait_until("audio", |r| r.audio.len() > 5);
        pod.hang_up();
        assert_eq!(reason.recv_timeout(Duration::from_secs(2)).unwrap(), CloseReason::DeviceClosed);
        let after = Instant::now();
        assert!(s.set_volume(10.0).is_err() && after.elapsed() < Duration::from_secs(1));
    }
}
