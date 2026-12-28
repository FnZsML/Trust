use crate::session::SessionCommand;
use crate::tailscale::EdgeSide;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

pub struct CaptureShared {
    pub remote_active: AtomicBool,
    pub peer_connected: AtomicBool,
    /// 0 = Off, 1 = Left, 2 = Right
    pub edge_side: AtomicU8,
}

impl CaptureShared {
    pub fn new(edge: EdgeSide) -> Self {
        Self {
            remote_active: AtomicBool::new(false),
            peer_connected: AtomicBool::new(false),
            edge_side: AtomicU8::new(edge_to_u8(edge)),
        }
    }

    pub fn set_edge(&self, edge: EdgeSide) {
        self.edge_side.store(edge_to_u8(edge), Ordering::Relaxed);
    }

    pub fn set_peer_connected(&self, connected: bool) {
        let was_connected = self.peer_connected.swap(connected, Ordering::SeqCst);
        if !connected {
            self.remote_active.store(false, Ordering::SeqCst);
        } else if !was_connected {
            // Grace period right after connecting so edge-switching doesn't immediately yank the cursor
            #[cfg(windows)]
            if let Some(g) = HOOK_GLOBALS.get() {
                g.last_switch_ms.store(now_ms() + 800, Ordering::Relaxed);
            }
        }
    }

    pub fn is_remote_active(&self) -> bool {
        self.remote_active.load(Ordering::SeqCst)
    }

    pub fn set_remote_active(&self, active: bool) {
        if active && !self.peer_connected.load(Ordering::SeqCst) {
            return;
        }
        self.remote_active.store(active, Ordering::SeqCst);
        #[cfg(windows)]
        if active {
            enter_remote_state(self.edge_side.load(Ordering::Relaxed));
        } else {
            exit_remote_to_edge(self.edge_side.load(Ordering::Relaxed));
        }
    }
}

fn edge_to_u8(edge: EdgeSide) -> u8 {
    match edge {
        EdgeSide::Off => 0,
        EdgeSide::Left => 1,
        EdgeSide::Right => 2,
    }
}

#[cfg(windows)]
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
const WM_APP_REHOOK_KB: u32 = 0x8001;

#[cfg(windows)]
struct HookGlobals {
    shared: Arc<CaptureShared>,
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    hook_thread_id: AtomicU32,
    ctrl_down: AtomicBool,
    alt_down: AtomicBool,
    pending_dx: AtomicI32,
    pending_dy: AtomicI32,
    /// Approximate remote cursor X for edge-return (0..1920)
    virtual_x: AtomicI32,
    /// Cooldown timestamp (ms) to prevent accidental immediate bounce-back
    last_switch_ms: AtomicU64,
    /// Lock edge-switching until this timestamp (ms) during Win+Shift+S screenshot
    edge_lock_until_ms: AtomicU64,
}

#[cfg(windows)]
static HOOK_GLOBALS: OnceLock<HookGlobals> = OnceLock::new();

#[cfg(windows)]
fn screen_metrics() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let h = GetSystemMetrics(SM_CYSCREEN).max(480);
        (w, h)
    }
}

#[cfg(windows)]
fn center_cursor() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
    let (w, h) = screen_metrics();
    unsafe {
        SetCursorPos(w / 2, h / 2);
    }
}

#[cfg(windows)]
fn enter_remote_state(edge: u8) {
    if let Some(g) = HOOK_GLOBALS.get() {
        g.pending_dx.store(0, Ordering::Relaxed);
        g.pending_dy.store(0, Ordering::Relaxed);
        g.ctrl_down.store(false, Ordering::Relaxed);
        g.alt_down.store(false, Ordering::Relaxed);
        // Right edge -> entering remote's left side (x = 40)
        // Left edge  -> entering remote's right side (x = 1880)
        let start_x = match edge {
            1 => 1800,
            2 => 120,
            _ => 960,
        };
        g.virtual_x.store(start_x, Ordering::Relaxed);
        g.last_switch_ms.store(now_ms(), Ordering::Relaxed);
        let tid = g.hook_thread_id.load(Ordering::Relaxed);
        if tid != 0 {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    tid,
                    WM_APP_REHOOK_KB,
                    0,
                    0,
                );
            }
        }
        let _ = g.cmd_tx.send(SessionCommand::SyncClipboard);
    }
    center_cursor();
}

#[cfg(windows)]
fn exit_remote_to_edge(edge: u8) {
    use windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos;
    let (w, h) = screen_metrics();
    if let Some(g) = HOOK_GLOBALS.get() {
        g.shared.remote_active.store(false, Ordering::Relaxed);
        g.pending_dx.store(0, Ordering::Relaxed);
        g.pending_dy.store(0, Ordering::Relaxed);
        g.ctrl_down.store(false, Ordering::Relaxed);
        g.alt_down.store(false, Ordering::Relaxed);
        g.last_switch_ms.store(now_ms(), Ordering::Relaxed);
        let _ = g.cmd_tx.send(SessionCommand::KvmRelease);
    }
    // Place local cursor slightly inside the edge so it doesn't immediately re-trigger
    let x = match edge {
        1 => 24,
        2 => (w - 25).max(24),
        _ => w / 2,
    };
    unsafe {
        SetCursorPos(x, h / 2);
    }
}

#[cfg(windows)]
unsafe extern "system" fn mouse_hook_proc(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, SetCursorPos, MSLLHOOKSTRUCT, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    if code >= 0 {
        if let Some(g) = HOOK_GLOBALS.get() {
            let connected = g.shared.peer_connected.load(Ordering::Relaxed);
            if !connected {
                if g.shared.remote_active.load(Ordering::Relaxed) {
                    g.shared.remote_active.store(false, Ordering::Relaxed);
                }
                return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
            }

            let ms = &*(lparam as *const MSLLHOOKSTRUCT);
            // Ignore injected events (LLMHF_INJECTED = 0x01)
            if (ms.flags & 0x01) != 0 {
                return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
            }

            let active = g.shared.remote_active.load(Ordering::Relaxed);
            let msg = wparam as u32;
            let edge = g.shared.edge_side.load(Ordering::Relaxed);
            let now = now_ms();
            let edge_locked = now < g.edge_lock_until_ms.load(Ordering::Relaxed);
            let in_cooldown = now < g.last_switch_ms.load(Ordering::Relaxed)
                || now.saturating_sub(g.last_switch_ms.load(Ordering::Relaxed)) < 450;

            // After finishing screenshot drag (left mouse button up), unlock edge after 1.2s
            if msg == WM_LBUTTONUP && edge_locked {
                g.edge_lock_until_ms.store(now + 1200, Ordering::Relaxed);
            }

            if !active {
                if msg == WM_MOUSEMOVE && edge != 0 && !edge_locked && !in_cooldown {
                    let (w, _h) = screen_metrics();
                    let hit = (edge == 1 && ms.pt.x <= 0)
                        || (edge == 2 && ms.pt.x >= w - 1);
                    if hit {
                        g.shared.remote_active.store(true, Ordering::Relaxed);
                        enter_remote_state(edge);
                        return 1;
                    }
                }
                return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
            }

            // Remote KVM active: coalesce deltas & swallow local mouse events
            match msg {
                WM_MOUSEMOVE => {
                    let (w, h) = screen_metrics();
                    let cx = w / 2;
                    let cy = h / 2;
                    let dx = (ms.pt.x - cx).clamp(-120, 120);
                    let dy = (ms.pt.y - cy).clamp(-120, 120);
                    if dx != 0 || dy != 0 {
                        // Track virtual remote X for seamless slide-back to local PC
                        if edge != 0 && !edge_locked && !in_cooldown {
                            let vx = g.virtual_x.fetch_add(dx, Ordering::Relaxed) + dx;
                            if edge == 2 && vx < -25 {
                                exit_remote_to_edge(edge);
                                return 1;
                            }
                            if edge == 1 && vx > 1945 {
                                exit_remote_to_edge(edge);
                                return 1;
                            }
                            let clamped = vx.clamp(0, 1920);
                            if clamped != vx {
                                g.virtual_x.store(clamped, Ordering::Relaxed);
                            }
                        }
                        g.pending_dx.fetch_add(dx, Ordering::Relaxed);
                        g.pending_dy.fetch_add(dy, Ordering::Relaxed);
                        SetCursorPos(cx, cy);
                    }
                    return 1;
                }
                WM_LBUTTONDOWN => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 0, down: true });
                    return 1;
                }
                WM_LBUTTONUP => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 0, down: false });
                    return 1;
                }
                WM_MBUTTONDOWN => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 1, down: true });
                    return 1;
                }
                WM_MBUTTONUP => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 1, down: false });
                    return 1;
                }
                WM_RBUTTONDOWN => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 2, down: true });
                    return 1;
                }
                WM_RBUTTONUP => {
                    let _ = g.cmd_tx.send(SessionCommand::KvmButton { button: 2, down: false });
                    return 1;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((ms.mouseData >> 16) as u16) as i16;
                    let dy = if delta > 0 { 1 } else if delta < 0 { -1 } else { 0 };
                    if dy != 0 {
                        let _ = g.cmd_tx.send(SessionCommand::KvmWheel { dy });
                    }
                    return 1;
                }
                _ => {}
            }
        }
    }

    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

#[cfg(windows)]
unsafe extern "system" fn keyboard_hook_proc(
    code: i32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, KBDLLHOOKSTRUCT, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    if code >= 0 {
        if let Some(g) = HOOK_GLOBALS.get() {
            let kb = &*(lparam as *const KBDLLHOOKSTRUCT);
            // Ignore injected events (LLKHF_INJECTED = 0x10)
            if (kb.flags & 0x10) != 0 {
                return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
            }

            let msg = wparam as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = kb.vkCode as u16;

            // Track Ctrl & Alt modifiers
            if vk == 0xA2 || vk == 0xA3 || vk == 0x11 {
                g.ctrl_down.store(down, Ordering::Relaxed);
            }
            if vk == 0xA4 || vk == 0xA5 || vk == 0x12 {
                g.alt_down.store(down, Ordering::Relaxed);
            }

            let connected = g.shared.peer_connected.load(Ordering::Relaxed);
            // Check BOTH tracked state and Windows GetAsyncKeyState so modifiers never desync
            let ctrl = g.ctrl_down.load(Ordering::Relaxed)
                || (GetAsyncKeyState(0x11) as u16 & 0x8000) != 0;
            let alt = g.alt_down.load(Ordering::Relaxed)
                || (GetAsyncKeyState(0x12) as u16 & 0x8000) != 0;
            let shift = (GetAsyncKeyState(0x10) as u16 & 0x8000) != 0;
            let win = (GetAsyncKeyState(0x5B) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(0x5C) as u16 & 0x8000) != 0;

            // Win + Shift + S (Snipping Tool): lock edge switching for 15s so dragging to edge never jumps screens
            if down && win && shift && vk == 0x53 {
                g.edge_lock_until_ms.store(now_ms() + 15_000, Ordering::Relaxed);
            }
            // Esc cancels screenshot edge lock early
            if down && vk == 0x1B && g.edge_lock_until_ms.load(Ordering::Relaxed) > now_ms() {
                g.edge_lock_until_ms.store(0, Ordering::Relaxed);
            }

            // 1-key toggle: ScrollLock (0x91) or Pause (0x13)
            if down && connected && (vk == 0x91 || vk == 0x13) {
                let next = !g.shared.remote_active.load(Ordering::Relaxed);
                if next {
                    g.shared.remote_active.store(true, Ordering::Relaxed);
                    enter_remote_state(g.shared.edge_side.load(Ordering::Relaxed));
                } else {
                    exit_remote_to_edge(g.shared.edge_side.load(Ordering::Relaxed));
                }
                return 1;
            }

            // Global Hotkey: Ctrl + Alt + Esc -> always release back to local PC
            if down && ctrl && alt && vk == 0x1B {
                exit_remote_to_edge(g.shared.edge_side.load(Ordering::Relaxed));
                return 1;
            }

            // Global Hotkey: Ctrl + Alt + Space -> toggle Local <-> Remote
            if down && connected && ctrl && alt && vk == 0x20 {
                let next = !g.shared.remote_active.load(Ordering::Relaxed);
                if next {
                    g.shared.remote_active.store(true, Ordering::Relaxed);
                    enter_remote_state(g.shared.edge_side.load(Ordering::Relaxed));
                } else {
                    exit_remote_to_edge(g.shared.edge_side.load(Ordering::Relaxed));
                }
                return 1;
            }

            if connected && g.shared.remote_active.load(Ordering::SeqCst) && (down || up) {
                let _ = g.cmd_tx.send(SessionCommand::KvmVk { vk, down });
                // Always let modifier KEYUP pass through to host so host never gets stuck modifiers
                // (e.g. after switching with Ctrl+Alt+Space)
                let is_mod = matches!(vk, 0x10..=0x12 | 0xA0..=0xA5);
                if up && is_mod {
                    return CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam);
                }
                return 1;
            }
        }
    }

    CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam)
}

/// Start global Windows mouse & keyboard hook thread + 120Hz mouse coalescer.
pub fn start_capture(shared: Arc<CaptureShared>, cmd_tx: mpsc::UnboundedSender<SessionCommand>) {
    #[cfg(windows)]
    {
        let _ = HOOK_GLOBALS.set(HookGlobals {
            shared,
            cmd_tx,
            hook_thread_id: AtomicU32::new(0),
            ctrl_down: AtomicBool::new(false),
            alt_down: AtomicBool::new(false),
            pending_dx: AtomicI32::new(0),
            pending_dy: AtomicI32::new(0),
            virtual_x: AtomicI32::new(960),
            last_switch_ms: AtomicU64::new(0),
            edge_lock_until_ms: AtomicU64::new(0),
        });

        // 200Hz coalescer thread: batches high-frequency mouse moves into low-latency packets
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_millis(5));
            if let Some(g) = HOOK_GLOBALS.get() {
                if g.shared.remote_active.load(Ordering::Relaxed) {
                    let dx = g.pending_dx.swap(0, Ordering::Relaxed);
                    let dy = g.pending_dy.swap(0, Ordering::Relaxed);
                    if dx != 0 || dy != 0 {
                        let _ = g.cmd_tx.send(SessionCommand::KvmMove { dx, dy });
                    }
                }
            }
        });

        std::thread::spawn(|| unsafe {
            #[link(name = "kernel32")]
            extern "system" {
                fn GetCurrentThreadId() -> u32;
            }
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
                UnhookWindowsHookEx, MSG, WH_KEYBOARD_LL, WH_MOUSE_LL,
            };

            if let Some(g) = HOOK_GLOBALS.get() {
                g.hook_thread_id.store(GetCurrentThreadId(), Ordering::Relaxed);
            }

            let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), std::ptr::null_mut(), 0);
            let mut kh = SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_hook_proc),
                std::ptr::null_mut(),
                0,
            );

            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if msg.message == WM_APP_REHOOK_KB {
                    if !kh.is_null() {
                        UnhookWindowsHookEx(kh);
                    }
                    kh = SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(keyboard_hook_proc),
                        std::ptr::null_mut(),
                        0,
                    );
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            if !mh.is_null() {
                UnhookWindowsHookEx(mh);
            }
            if !kh.is_null() {
                UnhookWindowsHookEx(kh);
            }
        });
    }
}
