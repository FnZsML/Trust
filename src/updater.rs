use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Arc, Mutex};

const GITHUB_LATEST_API: &str = "https://api.github.com/repos/FnZsML/Trust/releases/latest";
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Spawn a one-shot background check against GitHub Releases (uses Windows built-in curl.exe).
pub fn spawn_update_check(slot: Arc<Mutex<Option<UpdateInfo>>>) {
    std::thread::spawn(move || {
        if let Some(info) = fetch_latest_release() {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(info);
            }
        }
    });
}

fn fetch_latest_release() -> Option<UpdateInfo> {
    let out = Command::new("curl.exe")
        .args([
            "-fsSL",
            "--max-time",
            "8",
            "-H",
            "User-Agent: Trust-KVM",
            GITHUB_LATEST_API,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let tag = val.get("tag_name")?.as_str()?.trim();
    let latest = tag.trim_start_matches('v');
    if latest.is_empty() || latest == current_version() {
        return None;
    }

    let assets = val.get("assets")?.as_array()?;
    let download_url = assets
        .iter()
        .find_map(|a| {
            let name = a.get("name")?.as_str()?;
            if name.eq_ignore_ascii_case("trust.exe") {
                a.get("browser_download_url")?.as_str().map(|s| s.to_string())
            } else {
                None
            }
        })?;

    Some(UpdateInfo {
        version: latest.to_string(),
        download_url,
    })
}

/// Download new trust.exe and replace the running binary via a tiny temp cmd script.
pub fn trigger_self_update(download_url: String) -> Result<(), String> {
    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new_exe = current_exe.with_extension("exe.new");

    let status = Command::new("curl.exe")
        .args(["-fsSL", "--max-time", "120", "-o"])
        .arg(&new_exe)
        .arg(&download_url)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("Download failed: {e}"))?;

    if !status.success() || !new_exe.exists() {
        return Err("Download failed".to_string());
    }

    let bat_path = std::env::temp_dir().join("trust-self-update.cmd");
    let script = format!(
        "@echo off\r\n\
         timeout /t 1 /nobreak >nul\r\n\
         move /y \"{}\" \"{}\" >nul\r\n\
         start \"\" \"{}\"\r\n\
         del \"%~f0\"\r\n",
        new_exe.display(),
        current_exe.display(),
        current_exe.display()
    );
    std::fs::write(&bat_path, script).map_err(|e| e.to_string())?;

    Command::new("cmd")
        .args(["/C", "start", "", "/min"])
        .arg(&bat_path)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;

    std::process::exit(0);
}
