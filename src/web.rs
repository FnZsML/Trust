use crate::clipboard::ClipboardSync;
use crate::kvm;
use crate::session::SessionState;
use anyhow::Result;
use futures_util::StreamExt;
use serde::Deserialize;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

pub const WEB_HTTP_PORT: u16 = 47802;
pub const WEB_WS_PORT: u16 = 47803;

const WEB_UI_HTML: &str = include_str!("web_ui.html");

/// Detect the primary LAN IPv4 address of this machine without external crates.
pub fn detect_local_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                return addr.ip().to_string();
            }
        }
    }
    "127.0.0.1".to_string()
}

fn downloads_dir() -> PathBuf {
    let dir = directories::UserDirs::new()
        .and_then(|u| u.download_dir().map(|d| d.join("TwinDesk")))
        .unwrap_or_else(|| PathBuf::from("Downloads").join("TwinDesk"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn safe_filename(name: &str) -> String {
    Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload.bin")
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub async fn run_web_server(
    state: Arc<Mutex<SessionState>>,
    clipboard: Arc<ClipboardSync>,
) -> Result<()> {
    let ws_state = Arc::clone(&state);
    tokio::spawn(async move {
        if let Err(e) = run_ws_kvm_server(ws_state).await {
            warn!("Web WS KVM server stopped: {e}");
        }
    });

    let listener = TcpListener::bind(("0.0.0.0", WEB_HTTP_PORT)).await?;
    info!("iPhone/Web HTTP server listening on 0.0.0.0:{WEB_HTTP_PORT}");

    loop {
        let (stream, _addr) = listener.accept().await?;
        let st = Arc::clone(&state);
        let cb = Arc::clone(&clipboard);
        tokio::spawn(async move {
            if let Err(e) = handle_http_conn(stream, st, cb).await {
                warn!("HTTP connection error: {e}");
            }
        });
    }
}

async fn handle_http_conn(
    mut stream: TcpStream,
    state: Arc<Mutex<SessionState>>,
    clipboard: Arc<ClipboardSync>,
) -> Result<()> {
    // Read HTTP headers up to \r\n\r\n
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 32 * 1024 {
            write_response(&mut stream, "431 Request Header Fields Too Large", "text/plain", b"Headers too large").await?;
            return Ok(());
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            }
        }
    }

    let initial_body = &buf[header_end..];
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    match (method, path) {
        ("GET", "/") | ("GET", "/index.html") => {
            write_response(&mut stream, "200 OK", "text/html; charset=utf-8", WEB_UI_HTML.as_bytes()).await?;
        }
        ("GET", "/api/clipboard") => {
            let text = clipboard.current_text();
            write_response(&mut stream, "200 OK", "text/plain; charset=utf-8", text.as_bytes()).await?;
        }
        ("POST", "/api/clipboard") => {
            let cap = content_length.min(256 * 1024);
            let mut body = Vec::with_capacity(cap);
            body.extend_from_slice(&initial_body[..initial_body.len().min(cap)]);
            while body.len() < cap {
                let n = stream.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                let take = (cap - body.len()).min(n);
                body.extend_from_slice(&tmp[..take]);
            }
            let text = String::from_utf8_lossy(&body).to_string();
            clipboard.apply_remote(&text);
            if let Ok(mut s) = state.lock() {
                s.last_event = format!("Web clipboard received ({} chars)", text.len());
            }
            write_response(&mut stream, "200 OK", "text/plain", b"OK").await?;
        }
        ("GET", "/api/files") => {
            let dir = downloads_dir();
            let mut items = Vec::new();
            if let Ok(mut rd) = fs::read_dir(&dir).await {
                while let Ok(Some(entry)) = rd.next_entry().await {
                    if let Ok(meta) = entry.metadata().await {
                        if meta.is_file() {
                            let name = entry.file_name().to_string_lossy().to_string();
                            items.push(serde_json::json!({
                                "name": name,
                                "size": meta.len()
                            }));
                        }
                    }
                }
            }
            let json = serde_json::to_vec(&items)?;
            write_response(&mut stream, "200 OK", "application/json", &json).await?;
        }
        ("GET", p) if p.starts_with("/api/files/") => {
            let raw_name = &p["/api/files/".len()..];
            let decoded = percent_decode(raw_name);
            let safe = safe_filename(&decoded);
            let file_path = downloads_dir().join(&safe);
            match fs::File::open(&file_path).await {
                Ok(mut f) => {
                    let len = f.metadata().await.map(|m| m.len()).unwrap_or(0);
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        safe, len
                    );
                    stream.write_all(header.as_bytes()).await?;
                    let mut chunk = [0u8; 32 * 1024];
                    loop {
                        let n = f.read(&mut chunk).await?;
                        if n == 0 {
                            break;
                        }
                        stream.write_all(&chunk[..n]).await?;
                    }
                }
                Err(_) => {
                    write_response(&mut stream, "404 Not Found", "text/plain", b"File not found").await?;
                }
            }
        }
        ("POST", "/api/upload") => {
            let mut raw_name = "upload.bin".to_string();
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k == "name" && !v.is_empty() {
                        raw_name = percent_decode(v);
                    }
                }
            }
            let safe = safe_filename(&raw_name);
            let dest = downloads_dir().join(&safe);
            let mut file = fs::File::create(&dest).await?;
            let mut written: usize = 0;

            let init_take = initial_body.len().min(content_length);
            if init_take > 0 {
                file.write_all(&initial_body[..init_take]).await?;
                written += init_take;
            }
            while written < content_length {
                let n = stream.read(&mut tmp).await?;
                if n == 0 {
                    break;
                }
                let take = (content_length - written).min(n);
                file.write_all(&tmp[..take]).await?;
                written += take;
            }
            file.flush().await?;
            if let Ok(mut s) = state.lock() {
                s.last_event = format!("Received file from iPhone/Web: {} ({} bytes)", safe, written);
            }
            write_response(&mut stream, "200 OK", "text/plain", b"OK").await?;
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found").await?;
        }
    }

    Ok(())
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(tag = "t")]
enum WebKvmMsg {
    #[serde(rename = "move")]
    Move { dx: i32, dy: i32 },
    #[serde(rename = "click")]
    Click { button: u8 },
    #[serde(rename = "wheel")]
    Wheel { dy: i32 },
    #[serde(rename = "key")]
    Key { code: String },
    #[serde(rename = "text")]
    Text { text: String },
}

async fn run_ws_kvm_server(state: Arc<Mutex<SessionState>>) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", WEB_WS_PORT)).await?;
    info!("iPhone/Web WS KVM server listening on 0.0.0.0:{WEB_WS_PORT}");

    loop {
        let (stream, addr) = listener.accept().await?;
        let st = Arc::clone(&state);
        tokio::spawn(async move {
            if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                if let Ok(mut s) = st.lock() {
                    s.last_event = format!("iPhone/Web client connected ({})", addr.ip());
                }
                while let Some(Ok(msg)) = ws.next().await {
                    if let Message::Text(txt) = msg {
                        let allow = st.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if !allow {
                            continue;
                        }
                        if let Ok(cmd) = serde_json::from_str::<WebKvmMsg>(&txt) {
                            match cmd {
                                WebKvmMsg::Move { dx, dy } => kvm::inject_mouse_move(dx, dy),
                                WebKvmMsg::Click { button } => {
                                    kvm::inject_mouse_button(button, true);
                                    kvm::inject_mouse_button(button, false);
                                }
                                WebKvmMsg::Wheel { dy } => kvm::inject_mouse_wheel(dy),
                                WebKvmMsg::Key { code } => {
                                    if let Some(vk) = kvm::code_to_vk(&code) {
                                        kvm::inject_key_vk(vk, true);
                                        kvm::inject_key_vk(vk, false);
                                    }
                                }
                                WebKvmMsg::Text { text } => kvm::inject_unicode_text(&text),
                            }
                        }
                    }
                }
            }
        });
    }
}
