use anyhow::Result;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Tracks an in-flight incoming file transfer (`file.offer` -> `file.chunk` -> `file.end`)
pub struct IncomingFile {
    pub id: String,
    pub name: String,
    pub expected_size: u64,
    pub received_bytes: u64,
    pub dest_path: PathBuf,
    file: File,
    hasher: Sha256,
}

pub struct FileTransferManager {
    pub download_dir: PathBuf,
    incoming: HashMap<String, IncomingFile>,
}

impl FileTransferManager {
    pub fn new() -> Self {
        let download_dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("TwinDesk")))
            .unwrap_or_else(|| PathBuf::from("Downloads").join("TwinDesk"));
        let _ = fs::create_dir_all(&download_dir);

        Self {
            download_dir,
            incoming: HashMap::new(),
        }
    }

    /// Sanitize incoming filename to prevent path traversal
    fn safe_filename(name: &str) -> String {
        Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("received_file")
            .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_")
    }

    pub fn start_receive(&mut self, id: String, name: String, size: u64) -> Result<PathBuf> {
        let safe_name = Self::safe_filename(&name);
        let dest_path = self.download_dir.join(&safe_name);
        let file = File::create(&dest_path)?;

        self.incoming.insert(
            id.clone(),
            IncomingFile {
                id,
                name: safe_name,
                expected_size: size,
                received_bytes: 0,
                dest_path: dest_path.clone(),
                file,
                hasher: Sha256::new(),
            },
        );
        Ok(dest_path)
    }

    pub fn write_chunk(&mut self, id: &str, data: &[u8]) -> Result<()> {
        if let Some(entry) = self.incoming.get_mut(id) {
            entry.file.write_all(data)?;
            entry.hasher.update(data);
            entry.received_bytes += data.len() as u64;
        }
        Ok(())
    }

    pub fn finish_receive(&mut self, id: &str, expected_sha256: Option<&str>) -> Result<(bool, PathBuf)> {
        if let Some(mut entry) = self.incoming.remove(id) {
            entry.file.flush()?;
            let actual_hash = hex::encode(entry.hasher.finalize());
            let ok = match expected_sha256 {
                Some(exp) if !exp.is_empty() => exp.eq_ignore_ascii_case(&actual_hash),
                _ => true,
            };
            Ok((ok, entry.dest_path))
        } else {
            anyhow::bail!("Unknown transfer id: {id}")
        }
    }
}
