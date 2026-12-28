use serde::{Deserialize, Serialize};

/// TwinDesk Protocol v1 constants (compatible with shared/protocol.js)
pub const PROTOCOL_VERSION: u8 = 1;
pub const CONTROL_PORT: u16 = 47800;
pub const DISCOVERY_PORT: u16 = 47801;

pub const BEACON_INTERVAL_MS: u64 = 2000;
pub const DEVICE_STALE_MS: u64 = 10_000;
pub const PING_INTERVAL_MS: u64 = 1000;
pub const SESSION_TIMEOUT_MS: u64 = 8000;

/// UDP Discovery Beacon packet (`t: "beacon"`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeaconPacket {
    pub t: String,
    pub v: u8,
    pub id: String,
    pub name: String,
    pub port: u16,
    pub fp: String,
    pub os: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tv: Option<u8>,
}

/// UDP Discovery Probe packet (`t: "probe"`)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbePacket {
    pub t: String,
    pub v: u8,
    pub id: String,
}

/// Discovered peer on the local network
#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    pub id: String,
    pub name: String,
    pub os: String,
    pub address: String,
    pub port: u16,
    pub fp: String,
    pub is_tv: bool,
    pub last_seen_ms: u64,
}

/// Core control message envelope over WSS (TCP 47800)
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum ControlMessage {
    #[serde(rename = "hello")]
    Hello {
        v: u8,
        id: String,
        name: String,
        os: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fx: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fx2: Option<u8>,
    },
    #[serde(rename = "welcome")]
    Welcome {
        v: u8,
        id: String,
        name: String,
        os: String,
    },
    #[serde(rename = "ping")]
    Ping { ts: u64 },
    #[serde(rename = "pong")]
    Pong { ts: u64 },
    #[serde(rename = "clip")]
    Clip {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        ts: Option<u64>,
    },
    #[serde(rename = "bye")]
    Bye {},
}
