#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod discovery;
mod files;
mod identity;
mod kvm;
mod kvm_capture;
mod mirror;
mod protocol;
mod session;
mod tailscale;
mod updater;
mod web;

use clipboard::ClipboardSync;
use discovery::PeerMap;
use eframe::egui;
use identity::DeviceIdentity;
use kvm_capture::CaptureShared;
use mirror::MirrorState;
use session::{SessionCommand, SessionState};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tailscale::{AppConfig, EdgeSide, TailscalePeer};
use tokio::sync::mpsc;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

const BG_MAIN: egui::Color32 = egui::Color32::from_rgb(13, 16, 23);
const BG_CARD: egui::Color32 = egui::Color32::from_rgb(22, 27, 38);
const BG_INPUT: egui::Color32 = egui::Color32::from_rgb(16, 20, 29);
const BORDER_SUBTLE: egui::Color32 = egui::Color32::from_rgb(38, 46, 64);
const ACCENT: egui::Color32 = egui::Color32::from_rgb(59, 130, 246);
const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(238, 242, 249);
const TEXT_MUTED: egui::Color32 = egui::Color32::from_rgb(138, 150, 172);
const STATUS_OK: egui::Color32 = egui::Color32::from_rgb(34, 197, 94);

#[derive(PartialEq, Eq, Clone, Copy)]
enum ActiveTab {
    Phone,
    Devices,
}

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/trust-64.png");

fn load_app_icon_rgba() -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some((img.into_raw(), w, h))
}

fn create_tray() -> Option<(TrayIcon, MenuId, MenuId)> {
    let (rgba, w, h) = load_app_icon_rgba()?;
    let icon = Icon::from_rgba(rgba, w, h).ok()?;
    let menu = Menu::new();
    let show_item = MenuItem::new("Show Trust", true, None);
    let quit_item = MenuItem::new("Quit", true, None);
    let show_id = show_item.id().clone();
    let quit_id = quit_item.id().clone();
    let _ = menu.append(&show_item);
    let _ = menu.append(&quit_item);

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Trust")
        .with_icon(icon)
        .build()
        .ok()?;
    Some((tray, show_id, quit_id))
}

fn apply_modern_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG_MAIN;
    visuals.window_fill = BG_MAIN;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.faint_bg_color = BG_CARD;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = ACCENT;
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.rounding = egui::Rounding::same(8.0);
    visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(30, 37, 52);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.rounding = egui::Rounding::same(7.0);
    visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(40, 49, 68);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, ACCENT);
    visuals.widgets.hovered.rounding = egui::Rounding::same(7.0);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.rounding = egui::Rounding::same(7.0);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 8.0);
    ctx.set_style(style);
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(BG_CARD)
        .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
        .rounding(egui::Rounding::same(10.0))
        .inner_margin(egui::Margin::same(14.0))
}

fn main() -> eframe::Result<()> {
    tracing_subscriber::fmt::init();

    let identity = DeviceIdentity::load_or_generate().expect("failed to load/generate identity");
    let config = Arc::new(Mutex::new(AppConfig::load()));
    let initial_edge = config.lock().map(|c| c.edge_side).unwrap_or_default();
    let capture_shared = Arc::new(CaptureShared::new(initial_edge));
    let tailscale_info: Arc<Mutex<(Option<String>, Vec<TailscalePeer>)>> =
        Arc::new(Mutex::new((None, Vec::new())));

    let peers: PeerMap = Arc::new(Mutex::new(HashMap::new()));
    let session_state = Arc::new(Mutex::new(SessionState::default()));
    let mirror_state = Arc::new(Mutex::new(MirrorState::default()));
    let update_info: Arc<Mutex<Option<updater::UpdateInfo>>> = Arc::new(Mutex::new(None));
    updater::spawn_update_check(Arc::clone(&update_info));
    let clipboard = Arc::new(ClipboardSync::new());

    let (clip_tx, clip_rx) = mpsc::unbounded_channel::<clipboard::ClipboardPayload>();
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<SessionCommand>();
    clipboard.spawn_watcher(clip_tx);
    kvm_capture::start_capture(Arc::clone(&capture_shared), cmd_tx.clone());

    // Background Tailscale peer polling + auto-reconnect loop
    {
        let ts_info = Arc::clone(&tailscale_info);
        let cfg_bg = Arc::clone(&config);
        let st_bg = Arc::clone(&session_state);
        let tx_bg = cmd_tx.clone();
        std::thread::spawn(move || {
            let mut tick: u64 = 0;
            loop {
                if tick % 5 == 0 {
                    let res = tailscale::query_tailscale();
                    if let Ok(mut guard) = ts_info.lock() {
                        *guard = res;
                    }
                }
                let is_connected = st_bg
                    .lock()
                    .map(|s| s.connected_peer.is_some())
                    .unwrap_or(false);
                if !is_connected {
                    let target = cfg_bg.lock().ok().and_then(|c| {
                        if c.auto_connect {
                            c.saved_peer.clone()
                        } else {
                            None
                        }
                    });
                    if let Some(peer) = target {
                        let _ = tx_bg.send(SessionCommand::Connect {
                            name: peer.name,
                            address: peer.address,
                            port: peer.port,
                            expected_fp: String::new(),
                        });
                    }
                }
                tick = tick.wrapping_add(1);
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }

    let bg_identity = identity.clone();
    let bg_peers = Arc::clone(&peers);
    let bg_state = Arc::clone(&session_state);
    let bg_mirror = Arc::clone(&mirror_state);
    let bg_clipboard = Arc::clone(&clipboard);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async move {
            let disc_id = bg_identity.clone();
            tokio::spawn(async move {
                if let Err(e) = discovery::run_discovery(disc_id, bg_peers).await {
                    tracing::error!("Discovery stopped: {e}");
                }
            });

            let web_state = Arc::clone(&bg_state);
            let web_clipboard = Arc::clone(&bg_clipboard);
            tokio::spawn(async move {
                if let Err(e) = web::run_web_server(web_state, web_clipboard).await {
                    tracing::error!("Web server stopped: {e}");
                }
            });

            let m_state = Arc::clone(&bg_mirror);
            let m_session = Arc::clone(&bg_state);
            tokio::spawn(async move {
                if let Err(e) = mirror::run_mirror_ws_server(m_state, m_session).await {
                    tracing::error!("Mirror WS server stopped: {e}");
                }
            });

            if let Err(e) =
                session::run_session_manager(bg_identity, bg_state, bg_clipboard, clip_rx, cmd_rx)
                    .await
            {
                tracing::error!("Session manager stopped: {e}");
            }
        });
    });

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([440.0, 560.0])
        .with_min_inner_size([380.0, 460.0]);
    if let Some((rgba, width, height)) = load_app_icon_rgba() {
        viewport = viewport.with_icon(Arc::new(egui::IconData {
            rgba,
            width,
            height,
        }));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let web_url = format!("http://{}:{}", web::detect_local_ip(), web::WEB_HTTP_PORT);
    let (_tray, tray_show_id, tray_quit_id) = match create_tray() {
        Some((t, s, q)) => (Some(t), Some(s), Some(q)),
        None => (None, None, None),
    };

    eframe::run_native(
        "Trust",
        options,
        Box::new(|cc| {
            apply_modern_style(&cc.egui_ctx);
            Ok(Box::new(TwinDeskApp {
                identity,
                config,
                capture_shared,
                tailscale_info,
                peers,
                session_state,
                mirror_state,
                update_info,
                cmd_tx,
                manual_ip: String::new(),
                web_url,
                active_tab: ActiveTab::Devices,
                airplay_no_audio: true,
                mirror_texture: None,
                last_mirror_seq: 0,
                notice: String::new(),
                _tray,
                tray_show_id,
                tray_quit_id,
            }))
        }),
    )
}

struct TwinDeskApp {
    identity: DeviceIdentity,
    config: Arc<Mutex<AppConfig>>,
    capture_shared: Arc<CaptureShared>,
    tailscale_info: Arc<Mutex<(Option<String>, Vec<TailscalePeer>)>>,
    peers: PeerMap,
    session_state: Arc<Mutex<SessionState>>,
    mirror_state: Arc<Mutex<MirrorState>>,
    update_info: Arc<Mutex<Option<updater::UpdateInfo>>>,
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    manual_ip: String,
    web_url: String,
    active_tab: ActiveTab,
    airplay_no_audio: bool,
    mirror_texture: Option<egui::TextureHandle>,
    last_mirror_seq: u64,
    notice: String,
    _tray: Option<TrayIcon>,
    tray_show_id: Option<MenuId>,
    tray_quit_id: Option<MenuId>,
}

impl TwinDeskApp {
    fn open_downloads_dir() {
        let dir = directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(|d| d.join("TwinDesk")))
            .unwrap_or_else(|| std::path::PathBuf::from("Downloads").join("TwinDesk"));
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    }

    fn handle_tray_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if self.tray_show_id.as_ref() == Some(&ev.id) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            } else if self.tray_quit_id.as_ref() == Some(&ev.id) {
                std::process::exit(0);
            }
        }
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            if matches!(ev, TrayIconEvent::DoubleClick { .. }) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    fn handle_file_drop(&mut self, ctx: &egui::Context) {
        let dropped: Vec<_> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        for path in dropped {
            let has_peer = self
                .session_state
                .lock()
                .map(|s| s.connected_peer.is_some())
                .unwrap_or(false);
            if has_peer {
                let _ = self.cmd_tx.send(SessionCommand::SendFile(path));
            } else {
                let dest_dir = directories::UserDirs::new()
                    .and_then(|u| u.download_dir().map(|d| d.join("TwinDesk")))
                    .unwrap_or_else(|| std::path::PathBuf::from("Downloads").join("TwinDesk"));
                let _ = std::fs::create_dir_all(&dest_dir);
                if let Some(name) = path.file_name() {
                    let dest = dest_dir.join(name);
                    if std::fs::copy(&path, &dest).is_ok() {
                        if let Ok(mut s) = self.session_state.lock() {
                            s.last_event =
                                format!("Ready for Phone download: {}", name.to_string_lossy());
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for TwinDeskApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let has_live_web_mirror = self
            .mirror_state
            .lock()
            .map(|m| m.frame_seq > 0)
            .unwrap_or(false);
        ctx.request_repaint_after(Duration::from_millis(if has_live_web_mirror { 33 } else { 250 }));

        self.handle_tray_events(ctx);
        self.handle_file_drop(ctx);

        let state_snapshot = self
            .session_state
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();

        self.capture_shared
            .set_peer_connected(state_snapshot.connected_peer.is_some());

        // Bottom compact status bar
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::none()
                    .fill(BG_CARD)
                    .stroke(egui::Stroke::new(1.0, BORDER_SUBTLE))
                    .inner_margin(egui::Margin::symmetric(14.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(STATUS_OK, "●");
                    let footer = if !self.notice.is_empty() {
                        self.notice.as_str()
                    } else if !state_snapshot.last_event.is_empty() {
                        state_snapshot.last_event.as_str()
                    } else {
                        "Ready on local network"
                    };
                    ui.label(egui::RichText::new(footer).size(12.0).color(TEXT_MUTED));
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_MAIN).inner_margin(egui::Margin::same(16.0)))
            .show(ctx, |ui| {
                // Header
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("Trust")
                                .size(20.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "v{}  •  {}  •  ID {}",
                                updater::current_version(),
                                self.identity.name,
                                &self.identity.fingerprint[..8]
                            ))
                            .size(11.5)
                            .color(TEXT_MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Hide to Tray").clicked() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                        }
                    });
                });

                // Optional update banner when a newer GitHub Release is available
                let pending_update = self.update_info.lock().ok().and_then(|g| g.clone());
                if let Some(upd) = pending_update {
                    ui.add_space(8.0);
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(24, 42, 74))
                        .stroke(egui::Stroke::new(1.0_f32, ACCENT))
                        .rounding(egui::Rounding::same(8.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    egui::RichText::new(format!("Update tersedia: v{}", upd.version))
                                        .size(12.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.button("Update Sekarang").clicked() {
                                        self.notice = format!("Mengunduh Trust v{}…", upd.version);
                                        let url = upd.download_url.clone();
                                        std::thread::spawn(move || {
                                            let _ = updater::trigger_self_update(url);
                                        });
                                    }
                                });
                            });
                        });
                }

                ui.add_space(12.0);

                // Symmetrical 2-tab bar
                let avail_w = ui.available_width();
                let tab_w = (avail_w - 8.0) / 2.0;
                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (ActiveTab::Devices, "PC / Laptop KVM"),
                        (ActiveTab::Phone, "Phone"),
                    ] {
                        let selected = self.active_tab == tab;
                        let btn = egui::Button::new(
                            egui::RichText::new(label)
                                .strong()
                                .color(if selected { egui::Color32::WHITE } else { TEXT_MUTED }),
                        )
                        .fill(if selected { ACCENT } else { BG_CARD })
                        .min_size(egui::vec2(tab_w, 34.0));
                        if ui.add(btn).clicked() {
                            self.active_tab = tab;
                        }
                    }
                });

                ui.add_space(12.0);

                egui::ScrollArea::vertical().show(ui, |ui| match self.active_tab {
                    ActiveTab::Phone => self.render_phone_tab(ui, &state_snapshot),
                    ActiveTab::Devices => self.render_devices_tab(ui, &state_snapshot),
                });
            });
    }
}

impl TwinDeskApp {
    fn render_phone_tab(&mut self, ui: &mut egui::Ui, state_snapshot: &SessionState) {
        // Card 1: Web Companion (Trackpad, Clipboard, Files)
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("PHONE WEB COMPANION").size(11.0).strong().color(TEXT_MUTED));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(&self.web_url)
                    .monospace()
                    .size(15.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            let btn_w = (ui.available_width() - 8.0) / 2.0;
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new("Copy URL").fill(ACCENT).min_size(egui::vec2(btn_w, 32.0)))
                    .clicked()
                {
                    ui.ctx().copy_text(self.web_url.clone());
                    self.notice = "URL copied to clipboard".to_string();
                }
                if ui
                    .add(egui::Button::new("Open Downloads").min_size(egui::vec2(btn_w, 32.0)))
                    .clicked()
                {
                    Self::open_downloads_dir();
                }
            });
        });

        ui.add_space(10.0);

        // Card 2: Screen Mirroring (Unified — no extra empty window!)
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("SCREEN MIRRORING").size(11.0).strong().color(TEXT_MUTED));
            ui.add_space(6.0);
            let btn_w = (ui.available_width() - 8.0) / 2.0;
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new("iPhone (AirPlay)")
                            .fill(ACCENT)
                            .min_size(egui::vec2(btn_w, 34.0)),
                    )
                    .clicked()
                {
                    self.notice = match mirror::launch_uxplay(self.airplay_no_audio) {
                        Ok(()) => "AirPlay active — open Control Center → Screen Mirroring on iPhone".to_string(),
                        Err(e) => e,
                    };
                }
                if ui
                    .add(egui::Button::new("Android (scrcpy)").min_size(egui::vec2(btn_w, 34.0)))
                    .clicked()
                {
                    self.notice = match mirror::launch_scrcpy() {
                        Ok(()) => "Android scrcpy mirror launched".to_string(),
                        Err(e) => e,
                    };
                }
            });
            ui.add_space(6.0);
            ui.checkbox(
                &mut self.airplay_no_audio,
                egui::RichText::new("AirPlay Low-Latency mode (disable audio)").color(TEXT_MUTED),
            );

            // Inline Web Mirror preview (only shown when a phone streams over WS 47804)
            if let Ok(ms) = self.mirror_state.lock() {
                if ms.frame_seq != self.last_mirror_seq && ms.width > 0 && ms.height > 0 {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([ms.width, ms.height], &ms.rgba);
                    match &mut self.mirror_texture {
                        Some(tex) => tex.set(img, egui::TextureOptions::LINEAR),
                        None => {
                            self.mirror_texture = Some(ui.ctx().load_texture(
                                "inline_phone_mirror",
                                img,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                    }
                    self.last_mirror_seq = ms.frame_seq;
                }
            }
            if let Some(tex) = &self.mirror_texture {
                ui.add_space(8.0);
                let max_w = ui.available_width();
                let sz = tex.size_vec2();
                let scale = (max_w / sz.x).min(280.0 / sz.y).min(1.0);
                ui.centered_and_justified(|ui| {
                    ui.image((tex.id(), sz * scale));
                });
            }
        });

        ui.add_space(10.0);

        // Card 3: Controls & Drag-Drop
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("CONTROLS & FILES").size(11.0).strong().color(TEXT_MUTED));
            ui.add_space(4.0);
            let mut allow_kvm = state_snapshot.accept_remote_kvm;
            if ui
                .checkbox(&mut allow_kvm, "Allow phone to control PC mouse & keyboard")
                .changed()
            {
                if let Ok(mut s) = self.session_state.lock() {
                    s.accept_remote_kvm = allow_kvm;
                }
            }
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new("Tip: Drag & drop any file into this window to send it to your phone's Files tab.")
                    .size(12.0)
                    .color(TEXT_MUTED),
            );
        });
    }

    fn render_devices_tab(&mut self, ui: &mut egui::Ui, state_snapshot: &SessionState) {
        let remote_active = self.capture_shared.is_remote_active();
        let (ts_self_ip, ts_peers) = self
            .tailscale_info
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();

        // Card 1: Seamless KVM Switch (Edge Switching + Global Hotkey + Auto-Reconnect)
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("SEAMLESS KVM CONTROL")
                        .size(11.0)
                        .strong()
                        .color(TEXT_MUTED),
                );
                if let Some(ip) = &ts_self_ip {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("Tailscale: {ip}"))
                                .size(11.0)
                                .monospace()
                                .color(STATUS_OK),
                        );
                    });
                }
            });
            ui.add_space(6.0);

            if let Some(peer_name) = &state_snapshot.connected_peer {
                let btn_label = if remote_active {
                    format!("Controlling {}  (Click or Ctrl+Alt+Space to return)", peer_name)
                } else {
                    format!("Control {} Now  (Ctrl+Alt+Space)", peer_name)
                };
                let btn_fill = if remote_active { STATUS_OK } else { ACCENT };
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new(btn_label).strong().color(egui::Color32::WHITE))
                            .fill(btn_fill)
                            .min_size(egui::vec2(ui.available_width(), 36.0)),
                    )
                    .clicked()
                {
                    self.capture_shared.set_remote_active(!remote_active);
                }
            } else {
                ui.label(
                    egui::RichText::new("Not connected — pick a Tailscale or LAN device below.")
                        .size(12.5)
                        .color(TEXT_MUTED),
                );
            }

            ui.add_space(8.0);
            // Edge-switch selector
            let mut cur_edge = self
                .config
                .lock()
                .map(|c| c.edge_side)
                .unwrap_or_default();
            let mut auto_conn = self
                .config
                .lock()
                .map(|c| c.auto_connect)
                .unwrap_or(true);
            let saved_peer_label = self
                .config
                .lock()
                .ok()
                .and_then(|c| c.saved_peer.as_ref().map(|p| format!("{} ({})", p.name, p.address)));

            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Screen Edge:").size(12.0).color(TEXT_MUTED));
                for (side, label) in [
                    (EdgeSide::Off, "Off"),
                    (EdgeSide::Left, "Left"),
                    (EdgeSide::Right, "Right"),
                ] {
                    let selected = cur_edge == side;
                    if ui
                        .selectable_label(selected, label)
                        .clicked()
                    {
                        cur_edge = side;
                        self.capture_shared.set_edge(side);
                        if let Ok(mut cfg) = self.config.lock() {
                            cfg.edge_side = side;
                            cfg.save();
                        }
                    }
                }
            });

            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut auto_conn, "Auto-reconnect on startup")
                    .changed()
                {
                    if let Ok(mut cfg) = self.config.lock() {
                        cfg.auto_connect = auto_conn;
                        cfg.save();
                    }
                }
                if let Some(lbl) = saved_peer_label {
                    ui.label(egui::RichText::new(format!("({lbl})")).size(11.0).color(TEXT_MUTED));
                }
            });

            ui.label(
                egui::RichText::new("Switch: Slide Edge  •  ScrollLock / Pause  •  Ctrl+Alt+Space / Esc")
                    .size(11.0)
                    .color(TEXT_MUTED),
            );
        });

        ui.add_space(10.0);

        // Card 2: Tailscale & LAN Devices (Auto-detected, 1-click connect & remember)
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                egui::RichText::new("TAILSCALE & LAN DEVICES")
                    .size(11.0)
                    .strong()
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);

            let lan_list = self
                .peers
                .lock()
                .map(|m| m.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default();

            if ts_peers.is_empty() && lan_list.is_empty() {
                ui.label(
                    egui::RichText::new("Scanning Tailscale & local network…")
                        .size(12.5)
                        .color(TEXT_MUTED),
                );
            } else {
                for peer in &ts_peers {
                    ui.horizontal(|ui| {
                        let dot_col = if peer.online { STATUS_OK } else { TEXT_MUTED };
                        ui.colored_label(dot_col, "●");
                        ui.vertical(|ui| {
                            ui.strong(format!("{}  [TAILSCALE • {}]", peer.name, peer.os.to_uppercase()));
                            ui.label(
                                egui::RichText::new(format!("{}:{}", peer.ip, protocol::CONTROL_PORT))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.add(egui::Button::new("Connect").fill(ACCENT)).clicked() {
                                if let Ok(mut cfg) = self.config.lock() {
                                    cfg.saved_peer = Some(tailscale::saved_peer_from(
                                        peer.name.clone(),
                                        peer.ip.clone(),
                                    ));
                                    cfg.save();
                                }
                                let _ = self.cmd_tx.send(SessionCommand::Connect {
                                    name: peer.name.clone(),
                                    address: peer.ip.clone(),
                                    port: protocol::CONTROL_PORT,
                                    expected_fp: String::new(),
                                });
                            }
                        });
                    });
                    ui.separator();
                }

                for peer in lan_list {
                    ui.horizontal(|ui| {
                        let badge = if peer.is_tv { "TV" } else { peer.os.as_str() };
                        ui.vertical(|ui| {
                            ui.strong(format!("{}  [LAN • {}]", peer.name, badge.to_uppercase()));
                            ui.label(
                                egui::RichText::new(format!("{}:{}", peer.address, peer.port))
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Connect").clicked() {
                                if let Ok(mut cfg) = self.config.lock() {
                                    cfg.saved_peer = Some(tailscale::saved_peer_from(
                                        peer.name.clone(),
                                        peer.address.clone(),
                                    ));
                                    cfg.save();
                                }
                                let _ = self.cmd_tx.send(SessionCommand::Connect {
                                    name: peer.name.clone(),
                                    address: peer.address.clone(),
                                    port: peer.port,
                                    expected_fp: peer.fp.clone(),
                                });
                            }
                        });
                    });
                    ui.separator();
                }
            }
        });

        ui.add_space(10.0);

        // Card 3: Manual IP Fallback
        card_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(egui::RichText::new("CONNECT BY IP").size(11.0).strong().color(TEXT_MUTED));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let input_w = (ui.available_width() - 96.0).max(120.0);
                ui.add(
                    egui::TextEdit::singleline(&mut self.manual_ip)
                        .hint_text("100.x.y.z or 192.168.x.x")
                        .desired_width(input_w),
                );
                if ui
                    .add(egui::Button::new("Connect").fill(ACCENT).min_size(egui::vec2(86.0, 28.0)))
                    .clicked()
                    && !self.manual_ip.trim().is_empty()
                {
                    let ip = self.manual_ip.trim().to_string();
                    if let Ok(mut cfg) = self.config.lock() {
                        cfg.saved_peer = Some(tailscale::saved_peer_from(ip.clone(), ip.clone()));
                        cfg.save();
                    }
                    let _ = self.cmd_tx.send(SessionCommand::Connect {
                        name: ip.clone(),
                        address: ip,
                        port: protocol::CONTROL_PORT,
                        expected_fp: String::new(),
                    });
                }
            });
        });
    }
}
