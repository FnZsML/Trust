use crate::session::SessionState;
use anyhow::Result;
use futures_util::StreamExt;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tracing::info;

pub const MIRROR_WS_PORT: u16 = 47804;

pub struct MirrorState {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub frame_seq: u64,
    pub source_label: String,
    pub last_frame_at: Option<Instant>,
    pub fps: f32,
}

impl Default for MirrorState {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            frame_seq: 0,
            source_label: "Waiting for phone stream…".to_string(),
            last_frame_at: None,
            fps: 0.0,
        }
    }
}

/// Decode a JPEG frame into RGBA8 and store it in shared MirrorState.
pub fn push_jpeg_frame(state: &Arc<Mutex<MirrorState>>, jpeg_bytes: &[u8], source: &str) {
    let img = match image::load_from_memory_with_format(jpeg_bytes, image::ImageFormat::Jpeg) {
        Ok(i) => i.to_rgba8(),
        Err(_) => return,
    };
    let (w, h) = img.dimensions();
    let rgba = img.into_raw();
    let now = Instant::now();

    if let Ok(mut st) = state.lock() {
        if let Some(prev) = st.last_frame_at {
            let dt = now.duration_since(prev).as_secs_f32();
            if dt > 0.001 {
                let inst_fps = 1.0 / dt;
                st.fps = if st.fps == 0.0 {
                    inst_fps
                } else {
                    st.fps * 0.8 + inst_fps * 0.2
                };
            }
        }
        st.width = w as usize;
        st.height = h as usize;
        st.rgba = rgba;
        st.frame_seq = st.frame_seq.wrapping_add(1);
        st.source_label = source.to_string();
        st.last_frame_at = Some(now);
    }
}

/// WebSocket receiver on port 47804 for live phone mirror frames (Android / iPhone).
pub async fn run_mirror_ws_server(
    mirror_state: Arc<Mutex<MirrorState>>,
    session_state: Arc<Mutex<SessionState>>,
) -> Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", MIRROR_WS_PORT)).await?;
    info!("Phone Mirror WS server listening on 0.0.0.0:{MIRROR_WS_PORT}");

    loop {
        let (stream, addr) = listener.accept().await?;
        let ms = Arc::clone(&mirror_state);
        let ss = Arc::clone(&session_state);
        tokio::spawn(async move {
            let label = format!("Phone ({})", addr.ip());
            if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                if let Ok(mut s) = ss.lock() {
                    s.last_event = format!("Phone mirror connected: {}", addr.ip());
                }
                while let Some(Ok(msg)) = ws.next().await {
                    if let Message::Binary(bytes) = msg {
                        push_jpeg_frame(&ms, &bytes, &label);
                    }
                }
            }
        });
    }
}

fn find_tool(local_rel: &str, cmd_name: &str) -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let beside = dir.join("tools").join(local_rel);
            if beside.exists() {
                return beside.to_string_lossy().to_string();
            }
        }
    }
    let local = std::path::PathBuf::from(r"D:\twindesk-rust\tools").join(local_rel);
    if local.exists() {
        return local.to_string_lossy().to_string();
    }
    cmd_name.to_string()
}

/// Try launching external `scrcpy` (Android USB/Wi-Fi mirroring) in always-on-top floating mode.
pub fn launch_scrcpy() -> Result<(), String> {
    let bin = find_tool(r"scrcpy\scrcpy.exe", "scrcpy");
    std::process::Command::new(&bin)
        .args(["--always-on-top", "--max-size=1080", "--window-title=TwinDesk Android Mirror"])
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("scrcpy not found ({e}). Place in D:\\twindesk-rust\\tools\\scrcpy\\"))
}

/// Try launching external `uxplay` (iPhone AirPlay receiver) if installed on the PC.
pub fn launch_uxplay(no_audio: bool) -> Result<(), String> {
    let mut args = vec![
        "-n",
        "TwinDesk PC",
        "-s",
        "1920x1080@60",
        "-fps",
        "60",
        "-vsync",
        "no",
    ];
    if no_audio {
        args.extend_from_slice(&["-as", "0"]);
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tools").join("uxplay").join("uxplay-windows.exe"));
        }
    }
    candidates.push(std::path::PathBuf::from(
        r"D:\twindesk-rust\tools\uxplay\uxplay-windows.exe",
    ));
    for local_win in candidates {
        if local_win.exists() {
            let work_dir = local_win.parent().unwrap_or(std::path::Path::new("."));
            return std::process::Command::new(&local_win)
                .current_dir(work_dir)
                .args(&args)
                .spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed to start uxplay-windows.exe ({e})"));
        }
    }
    let bin = find_tool(r"uxplay\uxplay.exe", "uxplay");
    std::process::Command::new(&bin)
        .args(&args)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("uxplay not found ({e}). Place in D:\\twindesk-rust\\tools\\uxplay\\"))
}
