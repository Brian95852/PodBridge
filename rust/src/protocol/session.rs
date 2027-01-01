//! A single AirPlay 2 realtime audio session. Pairing is transient (HAP transient), so no PIN or long-term keys are
//! needed.

use crate::protocol::bplist::{self, Value};
use crate::protocol::clock::{self, PreciseTimer, ProAudio};
use crate::protocol::frames::{self, Opener, Sealer, TAG_SIZE};
use crate::protocol::mdns::ChannelMode;
use crate::protocol::priority::{QosFlows, WifiStreamingMode};
use crate::protocol::srp::SrpClient;
use crate::protocol::{alac, random, tlv8};
use crate::sync::{Cancel, lock};
use crate::t;
use chacha20poly1305::{AeadInPlace, ChaCha20Poly1305, KeyInit};
use hkdf::Hkdf;
use sha2::Sha512;
use socket2::SockRef;
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::NetworkManagement::QoS::{QOSTrafficTypeAudioVideo, QOSTrafficTypeVoice};
use windows::Win32::Networking::WinSock::{SIO_UDP_CONNRESET, SOCKET, WSAIoctl};
use windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL;

pub const SAMPLE_RATE: u32 = 44100;
pub const FRAMES_PER_PACKET: usize = 352;
pub const PACKET_SAMPLES: usize = FRAMES_PER_PACKET * 2;
const BACKLOG_SIZE: usize = 1024;
const RTP_HEADER: usize = 12;
const PAYLOAD: usize = alac::frame_size(PACKET_SAMPLES);
/// RTP header, encrypted ALAC frame, tag, and the last 8 bytes of the nonce.
pub const PACKET_SIZE: usize = RTP_HEADER + PAYLOAD + TAG_SIZE + 8;
const MAX_BURST_PACKETS: usize = 16;
const MAX_REQUEST_LOGS: u32 = 300;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(8);
const USER_AGENT: &str = "AirPlay/550.10";

pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;
pub type Packet = [i16; PACKET_SAMPLES];
type OnClosed = Box<dyn FnOnce(CloseReason, String) + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// Closed at our request.
    Local,
    /// The device closed the connection cleanly; usually another device took over the HomePod.
    DeviceClosed,
    /// Network error or the device stopped responding.
    Network,
}

#[derive(Debug)]
pub enum SessionError {
    Cancelled,
    /// The HomePod's timing packets do not reach this computer.
    FirewallBlocked,
    /// Text for the user.
    PairingRejected(String),
    Timeout(String),
    Rejected(&'static str, u16),
    Io(String),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            SessionError::Cancelled => f.write_str("cancelled"),
            SessionError::FirewallBlocked => f.write_str("the HomePod's timing packets are not reaching this computer"),
            SessionError::PairingRejected(text) | SessionError::Io(text) => f.write_str(text),
            SessionError::Timeout(request) => write!(f, "{request} got no reply"),
            SessionError::Rejected(step, code) => write!(f, "{step} rejected ({code})"),
        }
    }
}

impl std::error::Error for SessionError {}

impl From<std::io::Error> for SessionError {
    fn from(e: std::io::Error) -> Self {
        SessionError::Io(e.to_string())
    }
}

type Result<T> = std::result::Result<T, SessionError>;

pub trait PcmSource: Send + Sync {
    /// Fills the slice with 44100 Hz stereo 16-bit samples. Writes silence when nothing is playing; never blocks.
    fn read(&self, interleaved: &mut [i16]);
}

#[derive(Clone)]
pub struct SessionOptions {
    pub client_name: String,
    pub device_id: String,
    pub latency_frames: u32,
    pub network_priority: bool,
    pub channel: ChannelMode,
}

/// Reads each packet's audio from the capture once and hands the same samples to every session that asks for that
/// packet number, so a group never splits the capture between its HomePods.
pub struct PacketFanout {
    source: Arc<dyn PcmSource>,
    cache: Mutex<FanoutCache>,
}

struct FanoutCache {
    packets: Vec<(Option<u64>, Packet)>,
    newest: Option<u64>,
}

impl PacketFanout {
    /// About two seconds of packets, far more than sessions drift apart.
    const SLOTS: usize = 256;

    pub fn new(source: Arc<dyn PcmSource>) -> PacketFanout {
        let packets = vec![(None, [0; PACKET_SAMPLES]); Self::SLOTS];
        PacketFanout { source, cache: Mutex::new(FanoutCache { packets, newest: None }) }
    }

    pub fn read(&self, packet: u64, destination: &mut Packet) {
        let mut cache = lock(&self.cache);
        let newest = cache.newest;
        let (index, samples) = &mut cache.packets[packet as usize % Self::SLOTS];
        if *index != Some(packet) {
            if newest.is_some_and(|n| packet <= n) {
                destination.fill(0); // Too old to still be cached: a session that stalled for seconds.
                return;
            }
            self.source.read(samples);
            *index = Some(packet);
            *destination = *samples;
            cache.newest = Some(packet);
        } else {
            *destination = *samples;
        }
    }
}

/// Copies one channel into both, for a HomePod that plays one side of a stereo pair.
fn pick_channel(samples: &mut [i16], channel: ChannelMode) {
    let keep = match channel {
        ChannelMode::Stereo => return,
        ChannelMode::Left => 0,
        ChannelMode::Right => 1,
    };
    for frame in samples.as_chunks_mut::<2>().0 {
        *frame = [frame[keep]; 2];
    }
}

struct Response {
    code: u16,
    body: Vec<u8>,
}

impl Response {
    fn require(self, step: &'static str) -> Result<Response> {
        if (200..300).contains(&self.code) { Ok(self) } else { Err(SessionError::Rejected(step, self.code)) }
    }
}

struct Writer {
    stream: Option<TcpStream>,
    sealer: Option<Sealer>,
    cseq: u32,
}

/// Requests waiting for a reply. Replies are matched by CSeq, so a request that timed out cannot shift every later
/// reply by one.
#[derive(Default)]
struct Pending {
    waiting: Vec<(u32, SyncSender<Response>)>,
    closed: bool,
}

struct Backlog {
    packets: Vec<u8>,
    sequence: Vec<Option<u16>>,
}

pub struct AirPlaySession {
    host: Ipv4Addr,
    port: u16,
    options: SessionOptions,
    log: Logger,

    writer: Mutex<Writer>,
    opener: Mutex<Option<Opener>>,
    pending: Mutex<Pending>,
    event_stream: Mutex<Option<TcpStream>>,
    event_keys: Mutex<Option<(Sealer, Opener)>>,

    timing_socket: UdpSocket,
    control_socket: UdpSocket,
    audio_socket: UdpSocket,
    remote_control: Mutex<Option<SocketAddrV4>>,
    timing_requests: AtomicU32,
    requests_logged: AtomicU32,
    next_sequence: AtomicU16,
    qos: Mutex<Option<QosFlows>>,
    wifi: Mutex<Option<WifiStreamingMode>>,

    session_id: u32,
    dacp_id: String,
    active_remote: u32,
    uri: Mutex<String>,
    audio_key: Mutex<[u8; 32]>,
    set_up: AtomicBool,

    stop: Cancel,
    closed: AtomicBool,
    audio_done: Mutex<Option<Receiver<()>>>,
    backlog: Mutex<Backlog>,
    on_closed: Mutex<Option<OnClosed>>,

    receiver_latency_ms: Mutex<Option<i64>>,
    packets_sent: AtomicU64,
    retransmitted: AtomicU64,
}

fn new_udp() -> std::io::Result<UdpSocket> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // Room for bursts after a scheduling hiccup and for answering a large retransmit request at once.
    let options = SockRef::from(&socket);
    options.set_send_buffer_size(512 * 1024)?;
    options.set_recv_buffer_size(256 * 1024)?;
    // Windows reports an ICMP "port unreachable" as an error on the next receive; turn that off.
    let (disable, mut returned) = (0u32, 0u32);
    unsafe {
        WSAIoctl(
            SOCKET(socket.as_raw_socket() as usize),
            SIO_UDP_CONNRESET,
            Some((&raw const disable).cast()),
            4,
            None,
            0,
            &mut returned,
            None,
            None,
        )
    };
    Ok(socket)
}

fn port_of(socket: &UdpSocket) -> u16 {
    socket.local_addr().map_or(0, |a| a.port())
}

fn derive(secret: &[u8], salt: &str, info: &str) -> [u8; 32] {
    let mut key = [0; 32];
    Hkdf::<Sha512>::new(Some(salt.as_bytes()), secret)
        .expand(info.as_bytes(), &mut key)
        .expect("32 bytes is a valid HKDF length");
    key
}

fn uuid() -> String {
    let mut b = random::<16>();
    b[6] = b[6] & 0x0F | 0x40;
    b[8] = b[8] & 0x3F | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02X}")).collect();
    [&hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]].join("-")
}

impl AirPlaySession {
    pub fn new(host: Ipv4Addr, port: u16, options: SessionOptions, log: Logger) -> Result<Arc<AirPlaySession>> {
        let qos = if options.network_priority { QosFlows::new(log.clone()) } else { None };
        Ok(Arc::new(AirPlaySession {
            host,
            port,
            options,
            log,
            writer: Mutex::new(Writer { stream: None, sealer: None, cseq: 0 }),
            opener: Mutex::new(None),
            pending: Mutex::default(),
            event_stream: Mutex::new(None),
            event_keys: Mutex::new(None),
            timing_socket: new_udp()?,
            control_socket: new_udp()?,
            audio_socket: new_udp()?,
            remote_control: Mutex::new(None),
            timing_requests: AtomicU32::new(0),
            requests_logged: AtomicU32::new(0),
            next_sequence: AtomicU16::new(0),
            qos: Mutex::new(qos),
            wifi: Mutex::new(None),
            session_id: u32::from_le_bytes(random()) & 0x7FFF_FFFF | 1,
            dacp_id: random::<8>().iter().map(|b| format!("{b:02X}")).collect(),
            active_remote: u32::from_le_bytes(random()) & 0x7FFF_FFFF | 1,
            uri: Mutex::default(),
            audio_key: Mutex::default(),
            set_up: AtomicBool::new(false),
            stop: Cancel::default(),
            closed: AtomicBool::new(false),
            audio_done: Mutex::new(None),
            backlog: Mutex::new(Backlog {
                packets: vec![0; BACKLOG_SIZE * PACKET_SIZE],
                sequence: vec![None; BACKLOG_SIZE],
            }),
            on_closed: Mutex::new(None),
            receiver_latency_ms: Mutex::new(None),
            packets_sent: AtomicU64::new(0),
            retransmitted: AtomicU64::new(0),
        }))
    }

    /// Called once, from a background thread, when the session ends for whatever reason.
    pub fn on_closed(&self, callback: impl FnOnce(CloseReason, String) + Send + 'static) {
        *lock(&self.on_closed) = Some(Box::new(callback));
    }

    /// Time from packet arrival to sound, as reported by the HomePod in its SETUP reply.
    pub fn receiver_latency_ms(&self) -> Option<i64> {
        *lock(&self.receiver_latency_ms)
    }

    pub fn packets_sent(&self) -> u64 {
        self.packets_sent.load(Ordering::Relaxed)
    }

    pub fn packets_retransmitted(&self) -> u64 {
        self.retransmitted.load(Ordering::Relaxed)
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }

    fn spawn(self: &Arc<Self>, name: &str, body: impl FnOnce(&AirPlaySession) + Send + 'static) -> Result<()> {
        let session = self.clone();
        thread::Builder::new().name(name.to_owned()).spawn(move || body(&session))?;
        Ok(())
    }

    // ---------------------------------------------------------------- connection

    /// Connects, pairs and sets the stream up. Fails right away if the session is closed meanwhile.
    pub fn connect(self: &Arc<Self>) -> Result<()> {
        let stream = self.open_control()?;
        stream.set_nodelay(true)?;
        let IpAddr::V4(local) = stream.local_addr()?.ip() else {
            return Err(SessionError::Io("no IPv4 address".into()));
        };
        *lock(&self.uri) = format!("rtsp://{local}/{}", self.session_id);
        let reader = stream.try_clone()?;
        lock(&self.writer).stream = Some(stream);
        self.spawn("AirPlay RTSP", move |s| s.control_reader(reader))?;
        self.spawn("AirPlay timing", |s| s.timing_loop())?;
        self.spawn("AirPlay control", |s| s.control_loop())?;

        self.pair()?;
        self.request("GET", "/info", "RTSP/1.0", &[], None)?.require("GET /info")?;
        let setup = self.setup_session()?;
        self.set_up.store(true, Ordering::Relaxed);
        self.open_event_channel(&setup)?;
        let record = self.rtsp("RECORD")?;
        self.log(&format!("RECORD reply: {}", record.code));
        self.setup_stream()
    }

    /// Connects on a helper thread so that closing the session does not have to wait for the timeout.
    fn open_control(&self) -> Result<TcpStream> {
        let address = SocketAddr::from((self.host, self.port));
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || sender.send(TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)));
        loop {
            match receiver.recv_timeout(Duration::from_millis(50)) {
                Ok(stream) => return Ok(stream?),
                Err(RecvTimeoutError::Timeout) if !self.stop.is_cancelled() => {}
                Err(_) => return Err(SessionError::Cancelled),
            }
        }
    }

    fn pair(&self) -> Result<()> {
        let rejected = |text: &str| SessionError::PairingRejected(text.to_owned());
        let m2 = self.pair_post(&[(tlv8::METHOD, &[0]), (tlv8::STATE, &[1]), (tlv8::FLAGS, &[0x10])], "M2")?;
        let srp = SrpClient::new();
        let empty = Vec::new();
        let field = |tag| m2.get(&tag).unwrap_or(&empty);
        let result = srp
            .process("3939", field(tlv8::SALT), field(tlv8::PUBLIC_KEY))
            .ok_or_else(|| rejected("Invalid SRP parameters"))?;

        let m4 = self.pair_post(
            &[(tlv8::STATE, &[3]), (tlv8::PUBLIC_KEY, &srp.public_key()), (tlv8::PROOF, &result.proof)],
            "M4",
        )?;
        if !m4.get(&tlv8::PROOF).is_some_and(|proof| result.verify_server_proof(proof)) {
            return Err(rejected("Could not verify the device's pairing proof"));
        }

        let secret = &result.session_key;
        lock(&self.audio_key).copy_from_slice(&secret[..32]);
        let control = |info| derive(secret, "Control-Salt", info);
        *lock(&self.opener) = Some(Opener::new(&control("Control-Read-Encryption-Key")));
        lock(&self.writer).sealer = Some(Sealer::new(&control("Control-Write-Encryption-Key")));
        // The event channel runs in the reverse direction, so the read and write keys are swapped.
        let event = |info| derive(secret, "Events-Salt", info);
        *lock(&self.event_keys) = Some((
            Sealer::new(&event("Events-Read-Encryption-Key")),
            Opener::new(&event("Events-Write-Encryption-Key")),
        ));
        self.log("Pairing complete, control channel encrypted");
        Ok(())
    }

    fn pair_post(&self, items: &[(u8, &[u8])], step: &str) -> Result<HashMap<u8, Vec<u8>>> {
        let headers = [("Connection", "keep-alive"), ("X-Apple-HKP", "4")];
        let body = ("application/octet-stream", tlv8::encode(items));
        let response = self.request("POST", "/pair-setup", "HTTP/1.1", &headers, Some(body))?;
        if let code @ (403 | 470) = response.code {
            return Err(SessionError::PairingRejected(t!(
                "The HomePod refused pairing ({code}). In the Home app, check Home Settings > Speakers & TV > Allow Speaker & TV Access.",
                "HomePod eşleştirmeyi reddetti ({code}). Ev uygulamasında Ev Ayarları > Hoparlörler ve TV > Erişime İzin Ver seçeneğini kontrol et.",
                "HomePod 拒絕配對（{code}）。請在「家庭」App 的「家庭設定」中，檢查喇叭與電視（Speakers & TV）的取用權限。"
            )));
        }
        let fields = tlv8::decode(&response.require("pair-setup")?.body);
        match fields.get(&tlv8::ERROR) {
            Some(error) => Err(SessionError::PairingRejected(format!("{step} error {}", error.first().unwrap_or(&0)))),
            None => Ok(fields),
        }
    }

    fn setup_request(&self, step: &'static str, body: Value) -> Result<Value> {
        let uri = lock(&self.uri).clone();
        let body = ("application/x-apple-binary-plist", bplist::encode(&body));
        match self.request("SETUP", &uri, "RTSP/1.0", &[("X-Apple-StreamID", "1")], Some(body)) {
            // The HomePod syncs its clock with us before replying. If that request never arrived, the firewall is to blame.
            Err(SessionError::Timeout(_)) if self.timing_requests.load(Ordering::Relaxed) == 0 => {
                Err(SessionError::FirewallBlocked)
            }
            response => bplist::decode(&response?.require(step)?.body).map_err(|e| SessionError::Io(e.to_owned())),
        }
    }

    fn setup_session(&self) -> Result<Value> {
        let id = self.options.device_id.as_str();
        let reply = self.setup_request(
            "SETUP (session)",
            Value::dict([
                ("deviceID", id.into()),
                ("sessionUUID", uuid().as_str().into()),
                ("timingPort", i64::from(port_of(&self.timing_socket)).into()),
                ("timingProtocol", "NTP".into()),
                ("isMultiSelectAirPlay", true.into()),
                ("groupContainsGroupLeader", false.into()),
                ("macAddress", id.into()),
                ("model", "iPhone14,3".into()),
                ("name", self.options.client_name.as_str().into()),
                ("osBuildVersion", "20F66".into()),
                ("osName", "iPhone OS".into()),
                ("osVersion", "16.5".into()),
                ("senderSupportsRelay", false.into()),
                ("sourceVersion", "690.7.1".into()),
                ("statsCollectionEnabled", false.into()),
            ]),
        )?;
        self.log(&format!("Session SETUP complete: {}", reply.keys().join(", ")));
        Ok(reply)
    }

    fn open_event_channel(self: &Arc<Self>, setup: &Value) -> Result<()> {
        let Some(port) = port_in(setup, "eventPort") else { return Ok(()) };
        let stream = TcpStream::connect_timeout(&(self.host, port).into(), CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        *lock(&self.event_stream) = Some(stream.try_clone()?);
        self.spawn("AirPlay events", move |s| s.event_loop(stream))
    }

    fn setup_stream(&self) -> Result<()> {
        let latency = i64::from(self.options.latency_frames);
        let stream = Value::dict([
            ("audioFormat", 0x40000.into()),
            ("audioMode", "default".into()),
            ("controlPort", i64::from(port_of(&self.control_socket)).into()),
            ("ct", 2.into()),
            ("isMedia", true.into()),
            ("latencyMax", latency.max(88200).into()),
            ("latencyMin", latency.min(11025).into()),
            ("shk", Value::Data(lock(&self.audio_key).to_vec())),
            ("spf", (FRAMES_PER_PACKET as i64).into()),
            ("sr", i64::from(SAMPLE_RATE).into()),
            ("type", 0x60.into()),
            ("supportsDynamicStreamID", false.into()),
            ("streamConnectionID", i64::from(self.session_id).into()),
        ]);
        let reply = self.setup_request("SETUP (stream)", Value::dict([("streams", Value::Array(vec![stream]))]))?;
        let stream = reply.get("streams").and_then(Value::first).unwrap_or(&Value::Null);
        let data_port = port_in(stream, "dataPort")
            .ok_or_else(|| SessionError::Io("The HomePod did not report a data port".into()))?;
        let control_port = port_in(stream, "controlPort").unwrap_or(data_port);

        let data = SocketAddrV4::new(self.host, data_port);
        let control = SocketAddrV4::new(self.host, control_port);
        self.audio_socket.connect(data)?;
        *lock(&self.remote_control) = Some(control);
        match &*lock(&self.qos) {
            Some(qos) => {
                qos.add(&self.audio_socket, data, QOSTrafficTypeAudioVideo);
                qos.add(&self.control_socket, control, QOSTrafficTypeAudioVideo);
            }
            None if !self.options.network_priority => {
                self.log("Network priority off: packets sent unmarked, Wi-Fi left as it is")
            }
            None => {}
        }
        let latency = stream.get("arrivalToRenderLatencyMs").and_then(Value::as_int);
        *lock(&self.receiver_latency_ms) = latency;
        let latency = latency.map_or("?".into(), |ms| ms.to_string());
        self.log(&format!(
            "Stream SETUP complete: data={data_port} control={control_port} device latency={latency} ms"
        ));
        Ok(())
    }

    // ---------------------------------------------------------------- RTSP

    fn rtsp(&self, method: &str) -> Result<Response> {
        let uri = lock(&self.uri).clone();
        self.request(method, &uri, "RTSP/1.0", &[], None)
    }

    fn request(
        &self,
        method: &str,
        uri: &str,
        protocol: &str,
        headers: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<Response> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let cseq;
        {
            let mut writer = lock(&self.writer);
            writer.cseq += 1;
            cseq = writer.cseq;
            let mut head = format!(
                "{method} {uri} {protocol}\r\nCSeq: {cseq}\r\nUser-Agent: {USER_AGENT}\r\nDACP-ID: {id}\r\n\
                 Active-Remote: {remote}\r\nClient-Instance: {id}\r\nX-Apple-Client-Name: {name}\r\n",
                id = self.dacp_id,
                remote = self.active_remote,
                name = self.options.client_name,
            );
            for (name, value) in headers {
                head += &format!("{name}: {value}\r\n");
            }
            if let Some((content_type, body)) = &body {
                head += &format!("Content-Type: {content_type}\r\nContent-Length: {}\r\n", body.len());
            }
            head += "\r\n";
            let mut message = head.into_bytes();
            message.extend(body.into_iter().flat_map(|(_, body)| body));

            {
                let mut pending = lock(&self.pending);
                if pending.closed {
                    return Err(SessionError::Io("Control connection closed".into()));
                }
                pending.waiting.push((cseq, sender));
            }
            if let Some(sealer) = &mut writer.sealer {
                message = sealer.seal(&message);
            }
            let Some(stream) = &mut writer.stream else { return Err(SessionError::Io("Not connected".into())) };
            stream.write_all(&message)?;
        }
        receiver.recv_timeout(RESPONSE_TIMEOUT).map_err(|e| {
            lock(&self.pending).waiting.retain(|(c, _)| *c != cseq);
            match e {
                RecvTimeoutError::Timeout => SessionError::Timeout(format!("{method} {uri}")),
                RecvTimeoutError::Disconnected => SessionError::Io("Control connection closed".into()),
            }
        })
    }

    fn control_reader(&self, mut stream: TcpStream) {
        let mut buffer = [0; 16384];
        let mut plain = Vec::new();
        let (reason, detail) = loop {
            match stream.read(&mut buffer) {
                Ok(0) => break (CloseReason::DeviceClosed, String::new()),
                Ok(length) => {
                    match &mut *lock(&self.opener) {
                        Some(opener) => match opener.open(&buffer[..length]) {
                            Ok(opened) => plain.extend(opened),
                            Err(e) => break (CloseReason::Network, e.to_owned()),
                        },
                        None => plain.extend(&buffer[..length]),
                    }
                    while let Some(message) = Message::take(&mut plain) {
                        self.dispatch(message);
                    }
                }
                Err(e) => break (CloseReason::Network, e.to_string()),
            }
        };
        let reason = if self.stop.is_cancelled() { CloseReason::Local } else { reason };
        {
            // Dropping the senders wakes every request that still waits.
            let mut pending = lock(&self.pending);
            pending.closed = true;
            pending.waiting.clear();
        }
        self.shutdown(reason, detail);
    }

    fn dispatch(&self, message: Message) {
        let Some(code) = message.first_line.split(' ').nth(1).and_then(|c| c.parse().ok()) else { return };
        let mut pending = lock(&self.pending);
        if pending.waiting.is_empty() {
            return;
        }
        let index = match message.cseq.and_then(|c| c.parse::<u32>().ok()) {
            Some(cseq) => match pending.waiting.iter().position(|(c, _)| *c == cseq) {
                Some(index) => index,
                None => return, // The late reply to a request that timed out.
            },
            None => 0, // Without a CSeq, replies come in the order of the requests.
        };
        let _ = pending.waiting.remove(index).1.send(Response { code, body: message.body });
    }

    /// The HomePod sends POST /command on the event channel and closes the session within 30 seconds if unanswered.
    /// Keep the reply as bare as possible: extra headers silence the audio.
    fn event_loop(&self, mut stream: TcpStream) {
        let Some((mut sealer, mut opener)) = lock(&self.event_keys).take() else { return };
        let mut buffer = [0; 8192];
        let mut plain = Vec::new();
        let error = loop {
            match stream.read(&mut buffer) {
                Ok(0) => return,
                Ok(length) => match opener.open(&buffer[..length]) {
                    Ok(opened) => plain.extend(opened),
                    Err(e) => break e.to_owned(),
                },
                Err(e) => break e.to_string(),
            }
            while let Some(message) = Message::take(&mut plain) {
                let kind = bplist::decode(&message.body).ok().and_then(|body| body.get("type").cloned());
                self.log(&format!("Event: {} {}", message.first_line, kind.map_or("".into(), |k| format!("{k:?}"))));
                let cseq = message.cseq.map_or(String::new(), |c| format!("CSeq: {c}\r\n"));
                let reply = format!("RTSP/1.0 200 OK\r\nServer: AirTunes/550.10\r\n{cseq}\r\n");
                if stream.write_all(&sealer.seal(reply.as_bytes())).is_err() {
                    return;
                }
            }
        };
        if !self.stop.is_cancelled() {
            self.log(&format!("Event channel: {error}"));
        }
    }

    // ---------------------------------------------------------------- UDP

    /// Blocks for the next packet; None once the session is closed.
    fn receive(&self, socket: &UdpSocket, buffer: &mut [u8]) -> Option<(usize, SocketAddrV4)> {
        loop {
            let received = socket.recv_from(buffer);
            if self.stop.is_cancelled() {
                return None;
            }
            match received {
                // Only the HomePod has any business on these ports.
                Ok((length, SocketAddr::V4(from))) if *from.ip() == self.host => return Some((length, from)),
                Ok(_) => {}
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    fn timing_loop(&self) {
        clock::raise_thread_priority(THREAD_PRIORITY_ABOVE_NORMAL);
        let mut buffer = [0; 128];
        while let Some((length, from)) = self.receive(&self.timing_socket, &mut buffer) {
            if length < 32 {
                continue;
            }
            let now = clock::ntp_now().to_be_bytes();
            let mut reply = [0; 32];
            reply[..4].copy_from_slice(&[buffer[0], 0xD3, 0, 7]);
            reply[8..16].copy_from_slice(&buffer[24..32]);
            reply[16..24].copy_from_slice(&now);
            reply[24..].copy_from_slice(&now);
            let _ = self.timing_socket.send_to(&reply, from);
            if self.timing_requests.fetch_add(1, Ordering::Relaxed) == 0 {
                self.log("HomePod clock sync started");
                // Clock sync replies are tiny and their delay feeds straight into the HomePod's timeline estimate.
                if let Some(qos) = &*lock(&self.qos) {
                    qos.add(&self.timing_socket, from, QOSTrafficTypeVoice);
                }
            }
        }
    }

    /// Answers retransmit requests from the packets sent last.
    fn control_loop(&self) {
        clock::raise_thread_priority(THREAD_PRIORITY_ABOVE_NORMAL);
        let mut buffer = [0; 128];
        let mut resend = [0; PACKET_SIZE + 4];
        while let Some((length, from)) = self.receive(&self.control_socket, &mut buffer) {
            if length < 8 || buffer[1] & 0x7F != 0x55 {
                continue;
            }
            let lost = u16::from_be_bytes([buffer[4], buffer[5]]);
            let count = u16::from_be_bytes([buffer[6], buffer[7]]);
            let behind = self.next_sequence.load(Ordering::Relaxed).wrapping_sub(lost) as usize;
            let mut resent = 0;
            for i in 0..count.min(BACKLOG_SIZE as u16) {
                let sequence = lost.wrapping_add(i);
                let slot = sequence as usize % BACKLOG_SIZE;
                {
                    let backlog = lock(&self.backlog);
                    if backlog.sequence[slot] != Some(sequence) {
                        continue;
                    }
                    resend[4..].copy_from_slice(&backlog.packets[slot * PACKET_SIZE..][..PACKET_SIZE]);
                }
                resend[..2].copy_from_slice(&[0x80, 0xD6]);
                resend[2..4].copy_from_slice(&sequence.to_be_bytes());
                let _ = self.control_socket.send_to(&resend, from);
                self.retransmitted.fetch_add(1, Ordering::Relaxed);
                resent += 1;
            }
            // How far back the request reaches tells whether the resent audio can still be played in time.
            if self.requests_logged.fetch_add(1, Ordering::Relaxed) < MAX_REQUEST_LOGS {
                let ago = behind * FRAMES_PER_PACKET * 1000 / SAMPLE_RATE as usize;
                self.log(&format!("Retransmit request: {count} packets, oldest sent {ago} ms ago, {resent} resent"));
            }
        }
    }

    // ---------------------------------------------------------------- audio

    /// Starts sending. Sessions of a group share the fanout and the start time: packet N then carries the same audio
    /// and is played at the same instant on each HomePod.
    pub fn start_streaming(self: &Arc<Self>, source: Arc<PacketFanout>, start: Instant) -> Result<()> {
        if self.options.network_priority {
            *lock(&self.wifi) = WifiStreamingMode::enter(&self.log);
        }
        let (done, wait) = mpsc::channel();
        *lock(&self.audio_done) = Some(wait);
        self.spawn("AirPlay audio", move |s| {
            let _done: mpsc::Sender<()> = done; // dropped when the thread ends, which tells shutdown()
            s.audio_loop(&source, start);
        })?;
        self.spawn("AirPlay feedback", |s| s.feedback_loop())
    }

    fn audio_loop(&self, source: &PacketFanout, start: Instant) {
        let _pro_audio = ProAudio::enter();
        let timer = PreciseTimer::new();
        let cipher = ChaCha20Poly1305::new((&*lock(&self.audio_key)).into());
        let start_ntp = clock::ntp_at(start);
        let latency = self.options.latency_frames;

        let mut pcm: Packet = [0; PACKET_SAMPLES];
        let mut packet = [0; PACKET_SIZE];
        let mut sequence = u16::from_le_bytes(random());
        let mut counter = 0u64;
        let mut frames_sent = 0u64;

        self.send_sync(0, start_ntp, true);
        let mut next_sync = start + Duration::from_secs(1);

        while !self.stop.is_cancelled() {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(start).as_nanos();
            let target = (elapsed * SAMPLE_RATE as u128 / 1_000_000_000) as u64;

            for _ in 0..MAX_BURST_PACKETS {
                if frames_sent + FRAMES_PER_PACKET as u64 > target {
                    break;
                }
                source.read(frames_sent / FRAMES_PER_PACKET as u64, &mut pcm);
                pick_channel(&mut pcm, self.options.channel);

                packet[0] = 0x80;
                packet[1] = if counter == 0 { 0xE0 } else { 0x60 };
                packet[2..4].copy_from_slice(&sequence.to_be_bytes());
                packet[4..8].copy_from_slice(&(frames_sent as u32).wrapping_add(latency).to_be_bytes());
                packet[8..12].copy_from_slice(&self.session_id.to_be_bytes());
                let (header, body) = packet.split_at_mut(RTP_HEADER);
                let (payload, trailer) = body.split_at_mut(PAYLOAD);
                alac::encode(&pcm, payload);
                let nonce = frames::nonce(counter);
                let tag = cipher
                    .encrypt_in_place_detached(&nonce, &header[4..], payload)
                    .expect("a packet is far below the cipher's size limit");
                trailer[..TAG_SIZE].copy_from_slice(&tag);
                trailer[TAG_SIZE..].copy_from_slice(&nonce[4..]);
                counter += 1;

                {
                    let slot = sequence as usize % BACKLOG_SIZE;
                    let mut backlog = lock(&self.backlog);
                    backlog.packets[slot * PACKET_SIZE..][..PACKET_SIZE].copy_from_slice(&packet);
                    backlog.sequence[slot] = Some(sequence);
                }
                // Transient network errors are ignored; the feedback loop catches persistent ones.
                let _ = self.audio_socket.send(&packet);

                sequence = sequence.wrapping_add(1);
                self.next_sequence.store(sequence, Ordering::Relaxed);
                frames_sent += FRAMES_PER_PACKET as u64;
                self.packets_sent.fetch_add(1, Ordering::Relaxed);
            }

            // If the computer stalled for a long time (sleep, for example), skip ahead instead of trying to catch up.
            if target > frames_sent + SAMPLE_RATE as u64 {
                frames_sent = target / FRAMES_PER_PACKET as u64 * FRAMES_PER_PACKET as u64;
            }
            if now >= next_sync {
                self.send_sync(frames_sent, start_ntp, false);
                next_sync += Duration::from_secs(1);
            }
            let next_packet = (frames_sent + FRAMES_PER_PACKET as u64) as u128 * 1_000_000_000;
            let due = start + Duration::from_nanos(next_packet.div_ceil(SAMPLE_RATE as u128) as u64);
            timer.wait(due.saturating_duration_since(Instant::now()));
        }
    }

    /// Tells the HomePod which sample belongs to which moment.
    fn send_sync(&self, frames_sent: u64, start_ntp: u64, first: bool) {
        let Some(remote) = *lock(&self.remote_control) else { return };
        let rate = SAMPLE_RATE as u64;
        let offset = ((frames_sent / rate) << 32) | (((frames_sent % rate) << 32) / rate);
        let mut packet = [0; 20];
        packet[..4].copy_from_slice(&[if first { 0x90 } else { 0x80 }, 0xD4, 0, 7]);
        packet[4..8].copy_from_slice(&(frames_sent as u32).to_be_bytes());
        packet[8..16].copy_from_slice(&start_ntp.wrapping_add(offset).to_be_bytes());
        packet[16..].copy_from_slice(&(frames_sent as u32).wrapping_add(self.options.latency_frames).to_be_bytes());
        let _ = self.control_socket.send_to(&packet, remote);
    }

    fn feedback_loop(&self) {
        let mut failures = 0;
        while !self.stop.wait(Duration::from_secs(2)) {
            match self.request("POST", "/feedback", "RTSP/1.0", &[("Content-Length", "0")], None) {
                Ok(_) => failures = 0,
                Err(_) if failures == 0 => failures = 1,
                Err(e) => return self.shutdown(CloseReason::Network, e.to_string()),
            }
        }
    }

    /// Maps 0..100 percent onto AirPlay's -30..0 dB range; 0 is mute.
    pub fn set_volume(&self, percent: f64) -> Result<()> {
        let db = if percent < 0.5 { -144.0 } else { (percent * 3.0 - 300.0) / 10.0 };
        let uri = lock(&self.uri).clone();
        let body = ("text/parameters", format!("volume: {db:.6}").into_bytes());
        let response = self.request("SET_PARAMETER", &uri, "RTSP/1.0", &[], Some(body))?;
        if response.code != 200 {
            self.log(&format!("Volume rejected: {}", response.code));
        }
        Ok(())
    }

    pub fn volume(&self) -> Result<Option<f64>> {
        let uri = lock(&self.uri).clone();
        let body = ("text/parameters", b"volume\r\n".to_vec());
        let response = self.request("GET_PARAMETER", &uri, "RTSP/1.0", &[], Some(body))?;
        let text = String::from_utf8_lossy(&response.body);
        let db = text.split_once(':').and_then(|(_, v)| v.trim().parse::<f64>().ok());
        Ok(db.filter(|_| response.code == 200).map(|db| ((db + 30.0) * 100.0 / 30.0).clamp(0.0, 100.0)))
    }

    // ---------------------------------------------------------------- shutdown

    fn shutdown(&self, reason: CloseReason, detail: String) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.stop.cancel();
        if let Some(done) = lock(&self.audio_done).take() {
            let _ = done.recv_timeout(Duration::from_millis(500));
        }
        *lock(&self.wifi) = None;
        *lock(&self.qos) = None;
        // The receiving threads block without a timeout; a packet to themselves makes them see the stop flag.
        for socket in [&self.timing_socket, &self.control_socket] {
            if let Ok(waker) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) {
                let _ = waker.send_to(&[0], (Ipv4Addr::LOCALHOST, port_of(socket)));
            }
        }
        for stream in [lock(&self.writer).stream.take(), lock(&self.event_stream).take()].into_iter().flatten() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.log(&format!("Session closed: {reason:?} {detail}"));
        if let Some(callback) = lock(&self.on_closed).take() {
            callback(reason, detail);
        }
    }

    /// Says goodbye to the HomePod (so it is free right away) and closes. Takes at most 800 ms.
    pub fn stop(self: &Arc<Self>) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        if self.set_up.load(Ordering::Relaxed) {
            let (done, wait) = mpsc::channel();
            let sent = self.spawn("AirPlay teardown", move |s| {
                let _ = done.send(s.rtsp("TEARDOWN").map(|_| ()));
            });
            match sent.and_then(|()| {
                wait.recv_timeout(Duration::from_millis(800)).unwrap_or(Err(SessionError::Timeout("TEARDOWN".into())))
            }) {
                Ok(()) => {}
                Err(e) => self.log(&format!("TEARDOWN: {e}")),
            }
        }
        self.close();
    }

    /// Closes without telling the HomePod, for a connection that is dead anyway.
    pub fn close(&self) {
        self.shutdown(CloseReason::Local, String::new());
    }
}

fn port_in(value: &Value, key: &str) -> Option<u16> {
    value.get(key).and_then(Value::as_int).and_then(|p| u16::try_from(p).ok()).filter(|&p| p != 0)
}

/// An RTSP request or response.
pub struct Message {
    pub first_line: String,
    pub cseq: Option<String>,
    pub body: Vec<u8>,
}

impl Message {
    /// Removes the first complete message from the buffer.
    pub fn take(buffer: &mut Vec<u8>) -> Option<Message> {
        let head_end = buffer.windows(4).position(|w| w == b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
        let mut lines = head.split("\r\n");
        let first_line = lines.next().unwrap_or_default().to_owned();
        let (mut cseq, mut length) = (None, 0usize);
        for (name, value) in lines.filter_map(|l| l.split_once(':')) {
            match name.trim().to_ascii_lowercase().as_str() {
                "cseq" => cseq = Some(value.trim().to_owned()),
                "content-length" => length = value.trim().parse().unwrap_or(0),
                _ => {}
            }
        }
        let end = (head_end + 4).checked_add(length).filter(|&end| end <= buffer.len())?;
        let body = buffer[head_end + 4..end].to_vec();
        buffer.drain(..end);
        Some(Message { first_line, cseq, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI16;

    /// Every read returns the next number in the left channel and its negative in the right.
    #[derive(Default)]
    struct Counting(AtomicI16);

    impl PcmSource for Counting {
        fn read(&self, out: &mut [i16]) {
            let n = self.0.fetch_add(1, Ordering::Relaxed) + 1;
            out.as_chunks_mut().0.fill([n, -n]);
        }
    }

    #[test]
    fn group_shares_one_capture() {
        let source = Arc::new(Counting::default());
        let fanout = PacketFanout::new(source.clone());
        let (mut a, mut b) = ([0; PACKET_SAMPLES], [0; PACKET_SAMPLES]);
        for packet in 0..2 {
            fanout.read(packet, &mut a);
            fanout.read(packet, &mut b);
            assert_eq!(a, b);
        }
        assert_eq!(source.0.load(Ordering::Relaxed), 2);
        // A stalled session gets silence instead of stale audio.
        fanout.read(PacketFanout::SLOTS as u64, &mut a);
        fanout.read(0, &mut b);
        assert!(b.iter().all(|&x| x == 0));
    }

    #[test]
    fn channel_split() {
        let original = [10, -20, 30, -40];
        let (mut left, mut right) = (original, original);
        pick_channel(&mut left, ChannelMode::Left);
        pick_channel(&mut right, ChannelMode::Right);
        assert_eq!((left, right), ([10, 10, 30, 30], [-20, -20, -40, -40]));
    }

    #[test]
    fn late_reply_is_not_taken_for_the_next_one() {
        let options = SessionOptions {
            client_name: String::new(),
            device_id: String::new(),
            latency_frames: 0,
            network_priority: false,
            channel: ChannelMode::Stereo,
        };
        let session = AirPlaySession::new(Ipv4Addr::LOCALHOST, 1, options, Arc::new(|_| {})).unwrap();
        let (sender, reply) = mpsc::sync_channel(1);
        lock(&session.pending).waiting.push((8, sender));
        let message = |code: u16, cseq: &str| Message {
            first_line: format!("RTSP/1.0 {code} x"),
            cseq: Some(cseq.into()),
            body: Vec::new(),
        };
        session.dispatch(message(500, "7"));
        session.dispatch(message(200, "8"));
        assert_eq!(reply.try_recv().unwrap().code, 200);
    }

    #[test]
    fn messages_split_across_reads() {
        let wire = b"RTSP/1.0 200 OK\r\nCSeq: 7\r\ncontent-length: 3\r\n\r\nabcRTSP/1.0 404 x\r\n\r\n";
        let mut buffer = wire[..48].to_vec();
        assert!(Message::take(&mut buffer).is_none());
        buffer.extend(&wire[48..]);
        let first = Message::take(&mut buffer).unwrap();
        assert_eq!((first.cseq.as_deref(), first.body.as_slice()), (Some("7"), &b"abc"[..]));
        assert_eq!(Message::take(&mut buffer).unwrap().first_line, "RTSP/1.0 404 x");
        assert!(buffer.is_empty());
    }
}
