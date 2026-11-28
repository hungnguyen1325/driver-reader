use std::thread;
use std::time::Duration;

use crate::logger;

#[derive(Debug, Clone)]
pub struct ScanPasteOptions {
    pub post_scan_key: String,
    pub paste_delay_ms: u64,
    pub enter_delay_ms: u64,
    pub restore_clipboard: bool,
}

impl Default for ScanPasteOptions {
    fn default() -> Self {
        Self {
            post_scan_key: "enter".to_string(),
            paste_delay_ms: 150,
            enter_delay_ms: 250,
            restore_clipboard: false,
        }
    }
}

#[cfg(windows)]
pub fn get_clipboard_text() -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    let mut opened = false;
    for _ in 0..3 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    if !opened {
        return None;
    }

    let result = unsafe {
        let hdata = GetClipboardData(CF_UNICODETEXT);
        if hdata.is_null() {
            None
        } else {
            let ptr = GlobalLock(hdata) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                let text = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(hdata);
                Some(text)
            }
        }
    };

    unsafe {
        CloseClipboard();
    }
    result
}

#[cfg(not(windows))]
pub fn get_clipboard_text() -> Option<String> {
    None
}

#[cfg(windows)]
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    use std::ptr::{copy_nonoverlapping, null_mut};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    // Retry briefly in case another app temporarily owns the clipboard.
    let mut opened = false;
    for _ in 0..5 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            opened = true;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    if !opened {
        return Err("OpenClipboard failed".to_string());
    }

    unsafe {
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        if hmem.is_null() {
            CloseClipboard();
            return Err("GlobalAlloc failed".to_string());
        }

        let ptr = GlobalLock(hmem);
        if ptr.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("GlobalLock failed".to_string());
        }

        copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
        GlobalUnlock(hmem);

        if SetClipboardData(CF_UNICODETEXT, hmem).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return Err("SetClipboardData failed".to_string());
        }
        CloseClipboard();
    }

    Ok(())
}

#[cfg(not(windows))]
pub fn set_clipboard_text(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub fn handle_scanned_text(text: &str, opts: ScanPasteOptions) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_CONTROL,
        VK_RETURN, VK_TAB, VK_V,
    };

    fn key_input(vk: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    let previous_clipboard = if opts.restore_clipboard {
        get_clipboard_text()
    } else {
        None
    };

    if let Err(err) = set_clipboard_text(text) {
        logger::error(format!("Clipboard error: {err}"));
        return;
    }

    thread::spawn(move || {
        let paste_delay = opts.paste_delay_ms.min(5000);
        let enter_delay = opts.enter_delay_ms.min(5000);

        thread::sleep(Duration::from_millis(paste_delay));
        let paste = [
            key_input(VK_CONTROL, 0),
            key_input(VK_V, 0),
            key_input(VK_V, KEYEVENTF_KEYUP),
            key_input(VK_CONTROL, KEYEVENTF_KEYUP),
        ];
        let sent_paste = unsafe {
            SendInput(
                paste.len() as u32,
                paste.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent_paste == 0 {
            logger::error("Lỗi giả lập bàn phím (Ctrl+V)");
            return;
        }

        let follow_vk = match opts.post_scan_key.to_lowercase().as_str() {
            "tab" => Some(VK_TAB),
            "none" | "" => None,
            _ => Some(VK_RETURN),
        };

        if let Some(vk) = follow_vk {
            thread::sleep(Duration::from_millis(enter_delay));
            let key_seq = [key_input(vk, 0), key_input(vk, KEYEVENTF_KEYUP)];
            let sent = unsafe {
                SendInput(
                    key_seq.len() as u32,
                    key_seq.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                )
            };
            if sent == 0 {
                logger::error("Lỗi giả lập phím kết thúc sau khi dán");
            }
        }

        if let Some(prev) = previous_clipboard {
            thread::sleep(Duration::from_millis(150));
            let _ = set_clipboard_text(&prev);
        }
    });
}

#[cfg(not(windows))]
pub fn handle_scanned_text(_text: &str, _opts: ScanPasteOptions) {}
