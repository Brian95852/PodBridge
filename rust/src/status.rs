//! Local endpoint the browser extension reads to learn how much to delay video: http://127.0.0.1:47389/status.
//! Only reachable from this computer; without CORS headers web pages cannot read the reply, and the Host check blocks
//! DNS rebinding.
//!
//! The installer also uses it to close the app. That request needs a header of its own, which a web page cannot send
//! without permission from here, and it names the exe it means, so another copy of PodBridge is left alone.

use crate::{install, log};
use serde_json::Value;
use std::io::{Read, Result, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 47389;
const MAX_REQUEST: usize = 4096;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const QUIT_HEADER: &str = "X-PodBridge-Quit";

/// Serves until the program exits; returns the port.
pub fn serve(
    port: u16,
    status: impl Fn() -> Value + Send + Sync + 'static,
    quit: impl Fn() + Send + Sync + 'static,
) -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let handlers = Arc::new((status, quit));
    thread::Builder::new().name("Status endpoint".into()).spawn(move || {
        for client in listener.incoming() {
            match client {
                Ok(client) => {
                    let handlers = handlers.clone();
                    thread::spawn(move || answer(client, port, &handlers.0, &handlers.1));
                }
                Err(e) => {
                    log!("Status endpoint: {e}");
                    thread::sleep(Duration::from_secs(1));
                }
            }
        }
    })?;
    Ok(port)
}

fn answer(mut client: TcpStream, port: u16, status: &dyn Fn() -> Value, quit: &dyn Fn()) -> Result<()> {
    client.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    client.set_write_timeout(Some(REQUEST_TIMEOUT))?;
    let until = Instant::now() + REQUEST_TIMEOUT;
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < MAX_REQUEST && Instant::now() < until {
        match client.read(&mut buffer)? {
            0 => break,
            length => request.extend(&buffer[..length]),
        }
    }

    let request = String::from_utf8_lossy(&request);
    let mut lines = request.split("\r\n");
    let path = lines.next().and_then(|l| l.strip_prefix("GET ")).and_then(|l| l.split(' ').next()).unwrap_or("");
    let headers: Vec<_> = lines.filter_map(|l| l.split_once(':')).collect();
    let header = |name: &str| headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.trim());
    let host_ok = [format!("127.0.0.1:{port}"), format!("localhost:{port}")].iter().any(|h| h == header("Host"));
    let quit_ok = || install::own_path().is_ok_and(|own| own == header(QUIT_HEADER));
    let (code, body) = match path {
        _ if !host_ok => ("403 Forbidden", "{}".into()),
        "/status" => ("200 OK", status().to_string()),
        "/quit" if quit_ok() => {
            quit();
            ("200 OK", "{}".into())
        }
        _ => ("404 Not Found", "{}".into()),
    };
    write!(
        client,
        "HTTP/1.1 {code}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-store\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Asks the PodBridge that runs from this exe to quit and waits until it is gone. Does nothing if there is none.
pub fn ask_to_quit(port: u16, exe: &str, timeout: Duration) {
    let until = Instant::now() + timeout;
    // Windows takes two seconds to report a closed port; on this computer an open one answers at once.
    let connect = || TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_millis(300));
    let ask = || -> Result<bool> {
        let mut client = connect()?;
        client.set_read_timeout(Some(REQUEST_TIMEOUT))?;
        write!(client, "GET /quit HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{QUIT_HEADER}: {exe}\r\n\r\n")?;
        let mut reply = String::new();
        client.read_to_string(&mut reply)?;
        Ok(reply.starts_with("HTTP/1.1 200"))
    };
    if !ask().unwrap_or(false) {
        return;
    }
    // The port closes when the process ends.
    while connect().is_ok() && Instant::now() < until {
        thread::sleep(Duration::from_millis(100));
    }
    thread::sleep(Duration::from_millis(200));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn answers_only_local_hosts() {
        let quits = Arc::new(AtomicU32::new(0));
        let count = quits.clone();
        let quit = move || {
            count.fetch_add(1, Ordering::SeqCst);
        };
        let port = serve(0, || serde_json::json!({ "streaming": true, "latencyMs": 420 }), quit).unwrap();
        let get = |path: &str, host: &str| {
            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            write!(client, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            reply
        };
        let ok = get("/status", &format!("127.0.0.1:{port}"));
        assert!(ok.starts_with("HTTP/1.1 200") && ok.contains("\"latencyMs\":420") && !ok.contains("Access-Control"));
        assert!(get("/status", "evil.example:80").starts_with("HTTP/1.1 403"));
        assert!(get("/other", &format!("localhost:{port}")).starts_with("HTTP/1.1 404"));

        // Only the installer's request for this very exe closes the app.
        let own = install::own_path().unwrap();
        assert!(get("/quit", &format!("localhost:{port}")).starts_with("HTTP/1.1 404"));
        assert!(get("/quit", &format!("evil.example:80\r\n{QUIT_HEADER}: {own}")).starts_with("HTTP/1.1 403"));
        ask_to_quit(port, r"c:\elsewhere\podbridge.exe", Duration::ZERO);
        assert_eq!(quits.load(Ordering::SeqCst), 0);
        ask_to_quit(port, &own, Duration::ZERO);
        assert_eq!(quits.load(Ordering::SeqCst), 1);
    }
}
