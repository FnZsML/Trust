use anyhow::Result;
use rcgen::generate_simple_self_signed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use uuid::Uuid;

/// Local device identity (ID, display name, self-signed TLS cert + SHA-256 fingerprint)
#[derive(Clone, Serialize, Deserialize)]
pub struct DeviceIdentity {
    pub id: String,
    pub name: String,
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

impl DeviceIdentity {
    /// Directory for persisted identity & config (defaults to `D:\twindesk-rust\data`)
    pub fn data_dir() -> PathBuf {
        let preferred = PathBuf::from(r"D:\twindesk-rust\data");
        if PathBuf::from(r"D:\twindesk-rust").exists() {
            let _ = fs::create_dir_all(&preferred);
            return preferred;
        }
        let fallback = PathBuf::from("data");
        let _ = fs::create_dir_all(&fallback);
        fallback
    }

    /// Load persisted identity from disk, or generate and save a new one.
    pub fn load_or_generate() -> Result<Self> {
        let path = Self::data_dir().join("identity.json");
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(loaded) = serde_json::from_str::<Self>(&raw) {
                if !loaded.cert_pem.is_empty() && !loaded.key_pem.is_empty() {
                    return Ok(loaded);
                }
            }
        }
        let fresh = Self::generate()?;
        if let Ok(json) = serde_json::to_string_pretty(&fresh) {
            let _ = fs::write(&path, json);
        }
        Ok(fresh)
    }

    /// Generate a fresh local identity
    pub fn generate() -> Result<Self> {
        let id = Uuid::new_v4().to_string();
        let name = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "Windows-PC".to_string());

        let certified = generate_simple_self_signed(vec![
            "twindesk.local".to_string(),
            "localhost".to_string(),
        ])?;

        let cert_der = certified.cert.der();
        let mut hasher = Sha256::new();
        hasher.update(cert_der.as_ref());
        let fingerprint = hex::encode(hasher.finalize());

        Ok(Self {
            id,
            name,
            cert_pem: certified.cert.pem(),
            key_pem: certified.key_pair.serialize_pem(),
            fingerprint,
        })
    }
}
