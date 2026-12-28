use crate::identity::DeviceIdentity;
use crate::protocol::CONTROL_PORT;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeSide {
    Off,
    Left,
    Right,
}

impl Default for EdgeSide {
    fn default() -> Self {
        Self::Right
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SavedPeer {
    pub name: String,
    pub address: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub auto_connect: bool,
    pub saved_peer: Option<SavedPeer>,
    pub edge_side: EdgeSide,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            auto_connect: true,
            saved_peer: None,
            edge_side: EdgeSide::Right,
        }
    }
}

impl AppConfig {
    fn config_path() -> PathBuf {
        DeviceIdentity::data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(path, json);
        }
    }
}

#[derive(Debug, Clone)]
pub struct TailscalePeer {
    pub name: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
}

/// Query local Tailscale CLI (`tailscale status --json`) for peers and self IPv4.
/// Returns `(self_ipv4, peers)`. Runs silently with CREATE_NO_WINDOW on Windows.
pub fn query_tailscale() -> (Option<String>, Vec<TailscalePeer>) {
    let mut cmd = Command::new("tailscale");
    cmd.args(["status", "--json"]);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(output) = cmd.output() else {
        return (None, Vec::new());
    };
    if !output.status.success() {
        return (None, Vec::new());
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return (None, Vec::new());
    };

    let self_ip = val
        .get("Self")
        .and_then(|s| s.get("TailscaleIPs"))
        .and_then(|arr| arr.as_array())
        .and_then(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .find(|ip| !ip.contains(':'))
                .map(|s| s.to_string())
        });

    let mut peers = Vec::new();
    if let Some(peer_map) = val.get("Peer").and_then(|p| p.as_object()) {
        for (_k, p) in peer_map {
            let name = p
                .get("HostName")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let os = p
                .get("OS")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let online = p.get("Online").and_then(|v| v.as_bool()).unwrap_or(false);
            let ip = p
                .get("TailscaleIPs")
                .and_then(|arr| arr.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .find(|ip| !ip.contains(':'))
                        .map(|s| s.to_string())
                });
            if let Some(ip) = ip {
                peers.push(TailscalePeer {
                    name,
                    ip,
                    os,
                    online,
                });
            }
        }
    }
    // Sort: online Windows/desktop peers first, then alphabetically
    peers.sort_by(|a, b| {
        let a_win = a.os.eq_ignore_ascii_case("windows");
        let b_win = b.os.eq_ignore_ascii_case("windows");
        b.online
            .cmp(&a.online)
            .then_with(|| b_win.cmp(&a_win))
            .then_with(|| a.name.cmp(&b.name))
    });

    (self_ip, peers)
}

pub fn saved_peer_from(name: String, address: String) -> SavedPeer {
    SavedPeer {
        name,
        address,
        port: CONTROL_PORT,
    }
}
