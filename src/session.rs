use crate::clipboard::{ClipboardPayload, ClipboardSync};
use crate::files::FileTransferManager;
use crate::identity::DeviceIdentity;
use crate::kvm;
use crate::protocol::{CONTROL_PORT, PROTOCOL_VERSION};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{accept_async, client_async};
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub enum SessionCommand {
    Connect {
        name: String,
        address: String,
        port: u16,
        expected_fp: String,
    },
    SendFile(PathBuf),
    KvmMove {
        dx: i32,
        dy: i32,
    },
    KvmButton {
        button: u8,
        down: bool,
    },
    KvmWheel {
        dy: i32,
    },
    KvmKey {
        code: String,
        down: bool,
    },
    KvmVk {
        vk: u16,
        down: bool,
    },
    KvmRelease,
    SyncClipboard,
}

#[derive(Debug, Clone)]
pub struct SessionState {
    pub connected_peer: Option<String>,
    pub status_text: String,
    pub last_event: String,
    pub accept_remote_kvm: bool,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            connected_peer: None,
            status_text: "Listening on TCP 47800 (TLS WSS)".to_string(),
            last_event: "Idle".to_string(),
            accept_remote_kvm: true,
        }
    }
}

/// Custom TLS verifier that pins a TwinDesk peer's self-signed cert by SHA-256 fingerprint
#[derive(Debug)]
struct FingerprintVerifier {
    expected_fp: String,
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if !self.expected_fp.is_empty() {
            let mut hasher = Sha256::new();
            hasher.update(end_entity.as_ref());
            let actual = hex::encode(hasher.finalize());
            if !actual.eq_ignore_ascii_case(&self.expected_fp) {
                return Err(rustls::Error::General(format!(
                    "TLS fingerprint mismatch: expected {}, got {}",
                    self.expected_fp, actual
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

fn build_tls_acceptor(identity: &DeviceIdentity) -> Result<TlsAcceptor> {
    let mut cert_reader = Cursor::new(identity.cert_pem.as_bytes());
    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut cert_reader).collect::<std::result::Result<_, _>>()?;

    let mut key_reader = Cursor::new(identity.key_pem.as_bytes());
    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut key_reader)?
        .ok_or_else(|| anyhow::anyhow!("no private key found in PEM"))?;

    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;

    Ok(TlsAcceptor::from(Arc::new(config)))
}

fn build_tls_connector(expected_fp: String) -> TlsConnector {
    let config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(FingerprintVerifier { expected_fp }))
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

async fn send_file_over_broadcast(
    path: PathBuf,
    broadcast_tx: broadcast::Sender<String>,
    state: Arc<Mutex<SessionState>>,
) {
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .to_string();

    let Ok(meta) = tokio::fs::metadata(&path).await else {
        if let Ok(mut s) = state.lock() {
            s.last_event = format!("Cannot read file: {fname}");
        }
        return;
    };

    let Ok(mut file) = File::open(&path).await else {
        return;
    };

    let fid = Uuid::new_v4().to_string();
    let offer = json!({
        "t": "file.offer",
        "id": fid,
        "name": fname,
        "size": meta.len(),
        "index": 0,
        "count": 1
    })
    .to_string();
    let _ = broadcast_tx.send(offer);

    if let Ok(mut s) = state.lock() {
        s.last_event = format!("Sending file: {fname} ({} KB)…", meta.len() / 1024);
    }

    // Stream 64 KB base64 chunks (TwinDesk `file.chunk` compatible)
    let mut buf = vec![0u8; 64 * 1024];
    let mut seq: u64 = 0;
    let mut hasher = Sha256::new();

    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                let chunk = json!({
                    "t": "file.chunk",
                    "id": fid,
                    "seq": seq,
                    "data": B64.encode(&buf[..n])
                })
                .to_string();
                let _ = broadcast_tx.send(chunk);
                seq += 1;
            }
            Err(_) => return,
        }
    }

    let sha256 = hex::encode(hasher.finalize());
    let end = json!({
        "t": "file.end",
        "id": fid,
        "sha256": sha256
    })
    .to_string();
    let _ = broadcast_tx.send(end);

    if let Ok(mut s) = state.lock() {
        s.last_event = format!("Sent file: {fname}");
    }
}

/// Shared message loop for both inbound (host) and outbound (client) WSS streams.
/// Enforces a single active peer session via `conn_gen` so duplicate sockets never double-type or 2x-move.
async fn run_ws_loop<S>(
    ws_stream: tokio_tungstenite::WebSocketStream<S>,
    peer_label: String,
    is_client: bool,
    identity: DeviceIdentity,
    state: Arc<Mutex<SessionState>>,
    clipboard: Arc<ClipboardSync>,
    mut out_rx: broadcast::Receiver<String>,
    conn_gen: Arc<AtomicU64>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let my_gen = conn_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let mut files = FileTransferManager::new();
    let mut gen_check = tokio::time::interval(std::time::Duration::from_millis(250));
    let mut ping_interval = tokio::time::interval(std::time::Duration::from_secs(5));
    ping_interval.tick().await; // skip immediate first tick
    let mut last_rx = tokio::time::Instant::now();

    if is_client {
        let hello = json!({
            "t": "hello",
            "v": PROTOCOL_VERSION,
            "id": identity.id,
            "name": identity.name,
            "os": "win",
        })
        .to_string();
        let _ = ws_tx.send(Message::Text(hello.into())).await;
    }

    loop {
        tokio::select! {
            _ = gen_check.tick() => {
                if conn_gen.load(Ordering::SeqCst) != my_gen {
                    let _ = ws_tx.send(Message::Text(json!({"t":"bye"}).to_string().into())).await;
                    break;
                }
            }
            _ = ping_interval.tick() => {
                if last_rx.elapsed() > std::time::Duration::from_secs(15) {
                    warn!("WebSocket heartbeat timeout ({peer_label}), closing stale socket");
                    break;
                }
                let ping = json!({ "t": "ping", "ts": 0 }).to_string();
                let send_res = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    ws_tx.send(Message::Text(ping.into())),
                )
                .await;
                if !matches!(send_res, Ok(Ok(()))) {
                    break;
                }
            }
            Ok(outbound) = out_rx.recv() => {
                if conn_gen.load(Ordering::SeqCst) != my_gen {
                    break;
                }
                if ws_tx.send(Message::Text(outbound.into())).await.is_err() {
                    break;
                }
            }
            incoming = ws_rx.next() => {
                let Some(Ok(msg)) = incoming else { break };
                last_rx = tokio::time::Instant::now();
                let Message::Text(txt) = msg else { continue };
                let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else { continue };
                let msg_type = val.get("t").and_then(|v| v.as_str()).unwrap_or("");

                match msg_type {
                    "hello" => {
                        let peer_name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&peer_label).to_string();
                        if let Ok(mut s) = state.lock() {
                            s.connected_peer = Some(peer_name.clone());
                            s.status_text = format!("Connected to {peer_name}");
                            s.last_event = format!("Handshake OK ({peer_label})");
                        }
                        let welcome = json!({
                            "t": "welcome",
                            "v": PROTOCOL_VERSION,
                            "id": identity.id,
                            "name": identity.name,
                            "os": "win",
                        }).to_string();
                        let _ = ws_tx.send(Message::Text(welcome.into())).await;
                        let cur_clip = clipboard.current_text();
                        if !cur_clip.is_empty() {
                            let clip_msg = json!({ "t": "clip", "text": cur_clip }).to_string();
                            let _ = ws_tx.send(Message::Text(clip_msg.into())).await;
                        }
                    }
                    "welcome" => {
                        let peer_name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&peer_label).to_string();
                        if let Ok(mut s) = state.lock() {
                            s.connected_peer = Some(peer_name.clone());
                            s.status_text = format!("Connected to {peer_name}");
                            s.last_event = format!("Connected outbound ({peer_label})");
                        }
                        let cur_clip = clipboard.current_text();
                        if !cur_clip.is_empty() {
                            let clip_msg = json!({ "t": "clip", "text": cur_clip }).to_string();
                            let _ = ws_tx.send(Message::Text(clip_msg.into())).await;
                        }
                    }
                    "ping" => {
                        let ts = val.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);
                        let pong = json!({ "t": "pong", "ts": ts }).to_string();
                        let _ = ws_tx.send(Message::Text(pong.into())).await;
                    }
                    "clip" => {
                        if let Some(text) = val.get("text").and_then(|v| v.as_str()) {
                            clipboard.apply_remote(text);
                            if let Ok(mut s) = state.lock() {
                                s.last_event = format!("Clipboard synced ({} chars)", text.len());
                            }
                        }
                    }
                    "clip.img" => {
                        if let Some(b64) = val.get("png").and_then(|v| v.as_str()) {
                            let cb = Arc::clone(&clipboard);
                            let b64_owned = b64.to_string();
                            tokio::task::spawn_blocking(move || {
                                cb.apply_remote_image_b64(&b64_owned);
                            });
                            if let Ok(mut s) = state.lock() {
                                s.last_event = "Screenshot synced to clipboard".to_string();
                            }
                        }
                    }
                    // KVM / Remote Mouse & Keyboard injection
                    "k.mm" | "remote.mm" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            let dx = val.get("dx").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
                            let dy = val.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
                            kvm::inject_mouse_move(dx, dy);
                        }
                    }
                    "k.md" | "remote.md" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            let b = val.get("b").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                            kvm::inject_mouse_button(b, true);
                        }
                    }
                    "k.mu" | "remote.mu" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            let b = val.get("b").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
                            kvm::inject_mouse_button(b, false);
                        }
                    }
                    "k.wh" | "remote.wh" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            let dy = val.get("dy").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
                            kvm::inject_mouse_wheel(dy);
                        }
                    }
                    "k.kd" | "remote.kd" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            if let Some(code) = val.get("code").and_then(|v| v.as_str()) {
                                if let Some(vk) = kvm::code_to_vk(code) {
                                    kvm::inject_key_vk(vk, true);
                                }
                            }
                        }
                    }
                    "k.ku" | "remote.ku" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            if let Some(code) = val.get("code").and_then(|v| v.as_str()) {
                                if let Some(vk) = kvm::code_to_vk(code) {
                                    kvm::inject_key_vk(vk, false);
                                }
                            }
                        }
                    }
                    "remote.vkd" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            if let Some(vk) = val.get("vk").and_then(|v| v.as_u64()) {
                                kvm::inject_key_vk(vk as u16, true);
                            }
                        }
                    }
                    "remote.vku" => {
                        let allow = state.lock().map(|s| s.accept_remote_kvm).unwrap_or(false);
                        if allow {
                            if let Some(vk) = val.get("vk").and_then(|v| v.as_u64()) {
                                kvm::inject_key_vk(vk as u16, false);
                            }
                        }
                    }
                    "remote.release" => {
                        kvm::release_all_modifiers();
                    }
                    // File transfer receive
                    "file.offer" => {
                        let fid = val.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let fname = val.get("name").and_then(|v| v.as_str()).unwrap_or("file").to_string();
                        let fsize = val.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                        if files.start_receive(fid.clone(), fname.clone(), fsize).is_ok() {
                            let accept = json!({ "t": "file.accept", "id": fid }).to_string();
                            let _ = ws_tx.send(Message::Text(accept.into())).await;
                            if let Ok(mut s) = state.lock() {
                                s.last_event = format!("Receiving file: {fname}");
                            }
                        }
                    }
                    "file.chunk" => {
                        let fid = val.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(b64) = val.get("data").and_then(|v| v.as_str()) {
                            if let Ok(bytes) = B64.decode(b64) {
                                let _ = files.write_chunk(fid, &bytes);
                            }
                        }
                    }
                    "file.end" => {
                        let fid = val.get("id").and_then(|v| v.as_str()).unwrap_or("");
                        let sha = val.get("sha256").and_then(|v| v.as_str());
                        if let Ok((ok, path)) = files.finish_receive(fid, sha) {
                            let done = json!({
                                "t": "file.done",
                                "id": fid,
                                "ok": ok,
                                "path": path.display().to_string(),
                            }).to_string();
                            let _ = ws_tx.send(Message::Text(done.into())).await;
                            if let Ok(mut s) = state.lock() {
                                s.last_event = format!("Saved file: {}", path.display());
                            }
                        }
                    }
                    "bye" => break,
                    _ => {}
                }
            }
        }
    }

    // Always release any held modifier keys on disconnect so client keyboard never gets stuck
    kvm::release_all_modifiers();

    // Only clear connected_peer if we are still the active generation
    if conn_gen.load(Ordering::SeqCst) == my_gen {
        if let Ok(mut s) = state.lock() {
            s.connected_peer = None;
            s.status_text = "Listening on TCP 47800 (TLS WSS)".to_string();
            s.last_event = format!("Disconnected ({peer_label})");
        }
    }
}

/// Runs the TwinDesk-compatible TLS WSS host listener AND handles outbound client commands.
pub async fn run_session_manager(
    identity: DeviceIdentity,
    state: Arc<Mutex<SessionState>>,
    clipboard: Arc<ClipboardSync>,
    mut local_clip_rx: mpsc::UnboundedReceiver<ClipboardPayload>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCommand>,
) -> Result<()> {
    let acceptor = build_tls_acceptor(&identity)?;
    let listener = TcpListener::bind(format!("0.0.0.0:{CONTROL_PORT}")).await?;
    info!("TwinDesk Rust WSS host listening on 0.0.0.0:{CONTROL_PORT}");

    let (broadcast_tx, _) = broadcast::channel::<String>(256);
    let conn_gen = Arc::new(AtomicU64::new(0));

    // 1. Forward local clipboard changes (text + screenshots)
    let clip_tx = broadcast_tx.clone();
    tokio::spawn(async move {
        while let Some(payload) = local_clip_rx.recv().await {
            let msg = match payload {
                ClipboardPayload::Text(text) => json!({ "t": "clip", "text": text }).to_string(),
                ClipboardPayload::ImagePngBase64(png) => {
                    json!({ "t": "clip.img", "png": png }).to_string()
                }
            };
            let _ = clip_tx.send(msg);
        }
    });

    // 2. Handle UI commands (Connect, SendFile, KVM)
    let cmd_id = identity.clone();
    let cmd_state = Arc::clone(&state);
    let cmd_cb = Arc::clone(&clipboard);
    let cmd_bcast = broadcast_tx.clone();
    let cmd_gen = Arc::clone(&conn_gen);
    tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                SessionCommand::Connect {
                    name,
                    address,
                    port,
                    expected_fp,
                } => {
                    let st = Arc::clone(&cmd_state);
                    let id = cmd_id.clone();
                    let cb = Arc::clone(&cmd_cb);
                    let out_rx = cmd_bcast.subscribe();
                    let gen = Arc::clone(&cmd_gen);

                    if let Ok(mut s) = st.lock() {
                        s.status_text = format!("Connecting to {name} ({address}:{port})…");
                    }

                    tokio::spawn(async move {
                        let addr = format!("{address}:{port}");
                        match TcpStream::connect(&addr).await {
                            Ok(tcp) => {
                                let _ = tcp.set_nodelay(true);
                                let connector = build_tls_connector(expected_fp);
                                let server_name =
                                    ServerName::try_from("twindesk.local".to_string()).unwrap();
                                match connector.connect(server_name, tcp).await {
                                    Ok(tls) => {
                                        let url = format!("wss://{addr}/");
                                        match client_async(url, tls).await {
                                            Ok((ws, _)) => {
                                                run_ws_loop(ws, name, true, id, st, cb, out_rx, gen)
                                                    .await;
                                            }
                                            Err(e) => {
                                                if let Ok(mut s) = st.lock() {
                                                    s.last_event = format!("WS error: {e}");
                                                }
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        if let Ok(mut s) = st.lock() {
                                            s.last_event = format!("TLS error: {e}");
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                if let Ok(mut s) = st.lock() {
                                    s.last_event = format!("Connect failed: {e}");
                                }
                            }
                        }
                    });
                }
                SessionCommand::SendFile(path) => {
                    let tx = cmd_bcast.clone();
                    let st = Arc::clone(&cmd_state);
                    tokio::spawn(send_file_over_broadcast(path, tx, st));
                }
                SessionCommand::KvmMove { dx, dy } => {
                    let msg = json!({ "t": "remote.mm", "dx": dx, "dy": dy }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::KvmButton { button, down } => {
                    let t = if down { "remote.md" } else { "remote.mu" };
                    let msg = json!({ "t": t, "b": button }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::KvmWheel { dy } => {
                    let msg = json!({ "t": "remote.wh", "dx": 0, "dy": dy }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::KvmKey { code, down } => {
                    let t = if down { "remote.kd" } else { "remote.ku" };
                    let msg = json!({ "t": t, "code": code }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::KvmVk { vk, down } => {
                    let t = if down { "remote.vkd" } else { "remote.vku" };
                    let msg = json!({ "t": t, "vk": vk }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::KvmRelease => {
                    let msg = json!({ "t": "remote.release" }).to_string();
                    let _ = cmd_bcast.send(msg);
                }
                SessionCommand::SyncClipboard => {
                    let text = cmd_cb.current_text();
                    if !text.is_empty() {
                        let msg = json!({ "t": "clip", "text": text }).to_string();
                        let _ = cmd_bcast.send(msg);
                    }
                }
            }
        }
    });

    // 3. Accept inbound peer connections
    loop {
        let (tcp_stream, peer_addr) = listener.accept().await?;
        let _ = tcp_stream.set_nodelay(true);
        let acceptor = acceptor.clone();
        let id = identity.clone();
        let st = Arc::clone(&state);
        let cb = Arc::clone(&clipboard);
        let out_rx = broadcast_tx.subscribe();
        let gen = Arc::clone(&conn_gen);

        tokio::spawn(async move {
            let tls_stream = match acceptor.accept(tcp_stream).await {
                Ok(s) => s,
                Err(e) => {
                    warn!("TLS handshake failed from {peer_addr}: {e}");
                    return;
                }
            };
            let ws_stream = match accept_async(tls_stream).await {
                Ok(ws) => ws,
                Err(e) => {
                    warn!("WebSocket upgrade failed from {peer_addr}: {e}");
                    return;
                }
            };
            run_ws_loop(ws_stream, peer_addr.to_string(), false, id, st, cb, out_rx, gen).await;
        });
    }
}
