# TwinDesk Rust

Lightweight native Rust + `egui` desktop client compatible with the local TwinDesk protocol (no cloud/account required) for **Windows 11 ↔ iPhone / Android / Windows / Google TV**.

- **Release binary:** ~4.9 MB standalone `.exe` (no console window, System Tray enabled)
- **Data & Identity:** persisted at `D:\twindesk-rust\data\identity.json`

## Features
- **LAN Discovery & TwinDesk v1 Protocol:** UDP broadcast (`47801`) + TLS WSS host/client (`47800`) with SHA-256 cert fingerprint pinning.
- **2-Way Clipboard Sync:** Native Windows clipboard watcher (`arboard`) + live auto-refreshing Web UI for iPhone/Android.
- **File Transfer:** Drag & Drop to peers (`file.offer`/`file.chunk`/`file.end` + SHA-256) and upload/download via browser to `Downloads\TwinDesk`.
- **Remote KVM (Mouse & Keyboard):** Native Windows `SendInput` injection (`windows-sys`) + mobile Safari/Chrome touch trackpad & Unicode keyboard.
- **Phone Mirroring (Floating Window):**
  - **Android:** Web Screen Share (`ws://<IP>:47804`) or native 2-way USB/Wi-Fi control via `D:\twindesk-rust\tools\scrcpy\scrcpy.exe`.
  - **iPhone:** AirPlay Screen Mirroring (1080p60 + optional low-latency no-audio mode) via `D:\twindesk-rust\tools\uxplay\uxplay-windows.exe`.
- **System Tray:** Minimize/Hide to Tray with Show, Phone Mirror, and Quit actions.

## Ports
| Port | Protocol | Purpose |
|------|----------|---------|
| `47800` | TCP (TLS WSS) | TwinDesk peer session |
| `47801` | UDP | LAN peer discovery |
| `47802` | TCP (HTTP) | Embedded iPhone/Android Web UI |
| `47803` | TCP (WS) | Low-latency Web Trackpad & Keyboard |
| `47804` | TCP (WS) | Live Phone Mirror frame receiver |

## Quick Start
- **Run optimized release build:** double-click `run-release.cmd`
- **Dev build & run:** double-click `run.cmd`
- **iPhone / Android Web UI:** open `http://<LOCAL_IP>:47802` shown in the app window.
