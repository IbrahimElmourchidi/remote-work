//! How programs on this computer talk to the running agent. Shared by `rw` and
//! by the agent itself, which looks for one that is already running.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

fn settings_file(name: &str) -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("REMOTE_WORK_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("remote-work")))?;
    Some(dir.join(name))
}

/// Port from REMOTE_WORK_PORT, else the agent's saved settings, else the default.
pub fn port() -> u16 {
    if let Some(p) = std::env::var("REMOTE_WORK_PORT").ok().and_then(|p| p.parse().ok()) {
        return p;
    }
    settings_file("agent.json")
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["port"].as_u64())
        .map(|p| p as u16)
        .unwrap_or(protocol::DEFAULT_PORT)
}

/// Sends one request. Returns the reply's status, its body as far as it was
/// read along, and the connection.
pub fn open(method: &str, path: &str, body: &str, upgrade: bool) -> Result<(u16, Vec<u8>, TcpStream), String> {
    let port = port();
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))
        .map_err(|_| format!("the Remote Work agent is not running (nothing on port {port})."))?;
    let key = settings_file("local.key").and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    let connection = if upgrade { "Upgrade\r\nUpgrade: rw-terminal" } else { "close" };
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nX-Rw-Key: {key}\r\n\
         Content-Length: {}\r\nConnection: {connection}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        match s.read(&mut chunk) {
            Ok(0) => return Err("bad reply from the agent".into()),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(e.to_string()),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
    let status = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    Ok((status, raw.split_off(head_end + 4), s))
}

/// Sends a request and waits for the whole answer, however long that takes.
pub fn request(method: &str, path: &str, body: Option<&serde_json::Value>) -> Result<String, String> {
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let (status, mut reply, mut s) = open(method, path, &body, false)?;
    s.read_to_end(&mut reply).map_err(|e| e.to_string())?;
    let reply = String::from_utf8_lossy(&reply).into_owned();
    match status {
        200 => Ok(reply),
        404 => Err("the running agent is an older version. Restart Remote Work.".into()),
        _ => Err(reply.trim().to_string()),
    }
}
