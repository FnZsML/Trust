use crate::identity::DeviceIdentity;
use crate::protocol::{
    BeaconPacket, DiscoveredPeer, BEACON_INTERVAL_MS, CONTROL_PORT, DEVICE_STALE_MS,
    DISCOVERY_PORT, PROTOCOL_VERSION,
};
use anyhow::Result;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tracing::{debug, warn};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub type PeerMap = Arc<Mutex<HashMap<String, DiscoveredPeer>>>;

/// Starts UDP discovery on port 47801 (compatible with TwinDesk beacon/probe protocol)
pub async fn run_discovery(identity: DeviceIdentity, peers: PeerMap) -> Result<()> {
    let bind_addr: SocketAddr = format!("0.0.0.0:{DISCOVERY_PORT}").parse()?;
    let socket = UdpSocket::bind(bind_addr).await?;
    socket.set_broadcast(true)?;
    let socket = Arc::new(socket);

    // Task 1: Periodic broadcast beacon + prune stale peers
    let send_sock = Arc::clone(&socket);
    let send_id = identity.clone();
    let prune_peers = Arc::clone(&peers);
    tokio::spawn(async move {
        let broadcast_addr: SocketAddr = format!("255.255.255.255:{DISCOVERY_PORT}")
            .parse()
            .unwrap();
        let beacon = BeaconPacket {
            t: "beacon".to_string(),
            v: PROTOCOL_VERSION,
            id: send_id.id.clone(),
            name: send_id.name.clone(),
            port: CONTROL_PORT,
            fp: send_id.fingerprint.clone(),
            os: "win".to_string(),
            role: Some("host".to_string()),
            tv: None,
        };
        let payload = serde_json::to_vec(&beacon).unwrap_or_default();

        let mut interval = tokio::time::interval(Duration::from_millis(BEACON_INTERVAL_MS));
        loop {
            interval.tick().await;
            if let Err(e) = send_sock.send_to(&payload, broadcast_addr).await {
                debug!("Beacon broadcast error: {e}");
            }

            let cutoff = now_ms().saturating_sub(DEVICE_STALE_MS);
            if let Ok(mut map) = prune_peers.lock() {
                map.retain(|_, p| p.last_seen_ms >= cutoff);
            }
        }
    });

    // Task 2: Listen for incoming beacons & probes
    let mut buf = vec![0u8; 4096];
    loop {
        match socket.recv_from(&mut buf).await {
            Ok((len, src)) => {
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&buf[..len]) {
                    let msg_type = val.get("t").and_then(|v| v.as_str()).unwrap_or("");
                    match msg_type {
                        "beacon" => {
                            if let Ok(b) = serde_json::from_value::<BeaconPacket>(val) {
                                if b.id == identity.id {
                                    continue;
                                }
                                let peer = DiscoveredPeer {
                                    id: b.id.clone(),
                                    name: b.name,
                                    os: b.os,
                                    address: src.ip().to_string(),
                                    port: b.port,
                                    fp: b.fp,
                                    is_tv: b.tv.unwrap_or(0) == 1,
                                    last_seen_ms: now_ms(),
                                };
                                if let Ok(mut map) = peers.lock() {
                                    map.insert(b.id, peer);
                                }
                            }
                        }
                        "probe" => {
                            let reply = BeaconPacket {
                                t: "beacon".to_string(),
                                v: PROTOCOL_VERSION,
                                id: identity.id.clone(),
                                name: identity.name.clone(),
                                port: CONTROL_PORT,
                                fp: identity.fingerprint.clone(),
                                os: "win".to_string(),
                                role: Some("host".to_string()),
                                tv: None,
                            };
                            if let Ok(bytes) = serde_json::to_vec(&reply) {
                                let _ = socket.send_to(&bytes, src).await;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => {
                warn!("Discovery recv error: {e}");
            }
        }
    }
}
