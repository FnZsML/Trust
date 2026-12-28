#[cfg(windows)]
use windows_sys::Win32::Foundation::POINT;
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEINPUT,
};
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};

/// Inject 1:1 relative mouse movement on Windows (bypasses Windows mouse acceleration)
#[cfg(windows)]
pub fn inject_mouse_move(dx: i32, dy: i32) {
    unsafe {
        let mut pt = POINT { x: 0, y: 0 };
        if GetCursorPos(&mut pt) != 0 {
            SetCursorPos(pt.x + dx, pt.y + dy);
        }
    }
}

/// Inject mouse button down/up (0 = left, 1 = middle, 2 = right)
#[cfg(windows)]
pub fn inject_mouse_button(button: u8, down: bool) {
    let flag = match (button, down) {
        (0, true) => MOUSEEVENTF_LEFTDOWN,
        (0, false) => MOUSEEVENTF_LEFTUP,
        (1, true) => MOUSEEVENTF_MIDDLEDOWN,
        (1, false) => MOUSEEVENTF_MIDDLEUP,
        (2, true) => MOUSEEVENTF_RIGHTDOWN,
        (2, false) => MOUSEEVENTF_RIGHTUP,
        _ => return,
    };
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flag,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Inject vertical scroll wheel delta
#[cfg(windows)]
pub fn inject_mouse_wheel(dy: i32) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: (dy * 120) as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Inject keyboard key down/up using Windows Virtual-Key code + hardware scan code
#[cfg(windows)]
pub fn inject_key_vk(vk: u16, down: bool) {
    let is_extended = matches!(
        vk,
        0x21..=0x28 // PageUp, PageDown, End, Home, Arrows
        | 0x2D | 0x2E // Insert, Delete
        | 0x5B | 0x5C // LWin, RWin
        | 0xA3 | 0xA5 // RControl, RMenu
    );
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if is_extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = if vk == 0x5B || vk == 0x5C {
        0
    } else {
        unsafe { MapVirtualKeyW(vk as u32, 0) as u16 }
    };
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe {
        SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Release only modifier keys that are actually held down, so Windows never
/// spuriously triggers the native Start Menu from an orphan Win KEYUP.
#[cfg(windows)]
pub fn release_all_modifiers() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let mut win_held = false;
    for vk in [0x5Bu16, 0x5C] {
        if (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0 {
            win_held = true;
        }
    }
    if win_held {
        // Send unassigned VK 0xFF so releasing Win does not pop the Start Menu
        inject_key_vk(0xFF, true);
        inject_key_vk(0xFF, false);
    }
    for vk in [
        0x10u16, 0xA0, 0xA1, // Shift
        0x11, 0xA2, 0xA3, // Ctrl
        0x12, 0xA4, 0xA5, // Alt
        0x5B, 0x5C, // Win
    ] {
        if (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0 {
            inject_key_vk(vk, false);
        }
    }
}

/// Inject a UTF-8 string as Unicode keystrokes on Windows (ideal for iPhone web keyboard)
#[cfg(windows)]
pub fn inject_unicode_text(text: &str) {
    let mut inputs: Vec<INPUT> = Vec::new();
    for unit in text.encode_utf16() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: 0,
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });
    }
    if !inputs.is_empty() {
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

/// Map common Web KeyboardEvent.code strings (used by TwinDesk) to Windows VK codes
pub fn code_to_vk(code: &str) -> Option<u16> {
    match code {
        "Enter" => Some(0x0D),
        "Backspace" => Some(0x08),
        "Tab" => Some(0x09),
        "Escape" => Some(0x1B),
        "Space" => Some(0x20),
        "ArrowLeft" => Some(0x25),
        "ArrowUp" => Some(0x26),
        "ArrowRight" => Some(0x27),
        "ArrowDown" => Some(0x28),
        "Delete" => Some(0x2E),
        "Home" => Some(0x24),
        "End" => Some(0x23),
        "PageUp" => Some(0x21),
        "PageDown" => Some(0x22),
        "ControlLeft" | "ControlRight" => Some(0x11),
        "ShiftLeft" | "ShiftRight" => Some(0x10),
        "AltLeft" | "AltRight" => Some(0x12),
        s if s.starts_with("Key") && s.len() == 4 => {
            let ch = s.as_bytes()[3];
            if ch.is_ascii_uppercase() {
                Some(ch as u16)
            } else {
                None
            }
        }
        s if s.starts_with("Digit") && s.len() == 6 => {
            let ch = s.as_bytes()[5];
            if ch.is_ascii_digit() {
                Some(ch as u16)
            } else {
                None
            }
        }
        _ => None,
    }
}
