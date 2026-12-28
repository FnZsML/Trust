use arboard::{Clipboard, ImageData};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use image::{ImageBuffer, ImageFormat, Rgba};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text(String),
    ImagePngBase64(String),
}

/// Manages local Windows clipboard monitoring (text + screenshots/images)
/// and remote clipboard injection without causing echo loops.
pub struct ClipboardSync {
    last_text: Arc<Mutex<String>>,
    last_img_hash: Arc<Mutex<String>>,
}

impl ClipboardSync {
    pub fn new() -> Self {
        Self {
            last_text: Arc::new(Mutex::new(String::new())),
            last_img_hash: Arc::new(Mutex::new(String::new())),
        }
    }

    /// Read the current clipboard text (live read with fallback to cached)
    pub fn current_text(&self) -> String {
        if let Ok(mut cb) = Clipboard::new() {
            if let Ok(txt) = cb.get_text() {
                if !txt.is_empty() && txt.len() <= 256 * 1024 {
                    if let Ok(mut last) = self.last_text.lock() {
                        *last = txt.clone();
                    }
                    return txt;
                }
            }
        }
        self.last_text
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// Apply text received from a remote TwinDesk peer (with retry for Windows clipboard lock)
    pub fn apply_remote(&self, text: &str) {
        if let Ok(mut last) = self.last_text.lock() {
            if *last == text {
                return;
            }
            *last = text.to_string();
        }
        for _ in 0..4 {
            match Clipboard::new() {
                Ok(mut cb) => {
                    if cb.set_text(text.to_string()).is_ok() {
                        debug!("Applied remote clipboard text ({} bytes)", text.len());
                        return;
                    }
                }
                Err(e) => warn!("Failed to open clipboard: {e}"),
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Apply PNG image (base64) received from a remote TwinDesk peer (e.g. Win+Shift+S screenshot)
    pub fn apply_remote_image_b64(&self, b64: &str) {
        let Ok(png_bytes) = B64.decode(b64) else {
            return;
        };
        let Ok(img) = image::load_from_memory_with_format(&png_bytes, ImageFormat::Png) else {
            return;
        };
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        let raw = rgba.into_raw();

        let hash = hash_bytes(&raw);
        if let Ok(mut last) = self.last_img_hash.lock() {
            if *last == hash {
                return;
            }
            *last = hash;
        }

        for _ in 0..4 {
            if let Ok(mut cb) = Clipboard::new() {
                let data = ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: Cow::Borrowed(&raw),
                };
                if cb.set_image(data).is_ok() {
                    debug!("Applied remote clipboard image ({w}x{h})");
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Spawn a background polling loop that emits local clipboard text & image changes
    pub fn spawn_watcher(&self, tx: mpsc::UnboundedSender<ClipboardPayload>) {
        let last_text = Arc::clone(&self.last_text);
        let last_img_hash = Arc::clone(&self.last_img_hash);
        std::thread::spawn(move || {
            let mut cb = match Clipboard::new() {
                Ok(c) => c,
                Err(e) => {
                    warn!("Clipboard watcher init failed: {e}");
                    return;
                }
            };
            // Seed with current clipboard so we don't spam on startup
            if let Ok(initial) = cb.get_text() {
                if let Ok(mut last) = last_text.lock() {
                    *last = initial;
                }
            }
            if let Ok(img) = cb.get_image() {
                if let Ok(mut last) = last_img_hash.lock() {
                    *last = hash_bytes(&img.bytes);
                }
            }

            loop {
                std::thread::sleep(Duration::from_millis(450));

                // 1. Check text clipboard
                if let Ok(current) = cb.get_text() {
                    if !current.is_empty() && current.len() <= 256 * 1024 {
                        let changed = if let Ok(mut last) = last_text.lock() {
                            if *last != current {
                                *last = current.clone();
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if changed {
                            let _ = tx.send(ClipboardPayload::Text(current));
                            continue;
                        }
                    }
                }

                // 2. Check image clipboard (screenshots from Win+Shift+S, etc.)
                if let Ok(img) = cb.get_image() {
                    // Guard against giant raw bitmaps (> 16 MB RGBA)
                    if !img.bytes.is_empty() && img.bytes.len() <= 16 * 1024 * 1024 {
                        let hash = hash_bytes(&img.bytes);
                        let changed = if let Ok(mut last) = last_img_hash.lock() {
                            if *last != hash {
                                *last = hash;
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };
                        if changed {
                            if let Some(buf) = ImageBuffer::<Rgba<u8>, _>::from_raw(
                                img.width as u32,
                                img.height as u32,
                                img.bytes.into_owned(),
                            ) {
                                let mut png_out = Cursor::new(Vec::new());
                                if buf.write_to(&mut png_out, ImageFormat::Png).is_ok() {
                                    let b64 = B64.encode(png_out.into_inner());
                                    let _ = tx.send(ClipboardPayload::ImagePngBase64(b64));
                                }
                            }
                        }
                    }
                }
            }
        });
    }
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
