use std::sync::OnceLock;

use crate::logger;

static HOTPLUG_CALLBACK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

#[cfg(windows)]
pub fn start_listener<F>(on_device_change: F)
where
    F: Fn() + Send + Sync + 'static,
{
    use std::ptr::null_mut;
    use std::thread;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
        TranslateMessage, WM_DEVICECHANGE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    let _ = HOTPLUG_CALLBACK.set(Box::new(on_device_change));

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_DEVICECHANGE {
            logger::info("Phát hiện thay đổi thiết bị phần cứng (cắm/rút USB). Quét lại cổng COM...");
            if let Some(cb) = HOTPLUG_CALLBACK.get() {
                cb();
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    thread::spawn(|| unsafe {
        let hinstance = GetModuleHandleW(null_mut());
        let class_name: Vec<u16> = "SmartIDReaderHotplugWindow\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null_mut(),
            lpszClassName: class_name.as_ptr(),
        };

        if RegisterClassW(&wc) == 0 {
            logger::warn("Không thể đăng ký lớp cửa sổ theo dõi USB.");
            return;
        }

        // Must be a hidden top-level window (not HWND_MESSAGE) to receive WM_DEVICECHANGE broadcasts.
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance,
            null_mut(),
        );
        if hwnd.is_null() {
            logger::warn("Không thể tạo cửa sổ ẩn theo dõi WM_DEVICECHANGE.");
            return;
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}

#[cfg(not(windows))]
pub fn start_listener<F>(_on_device_change: F)
where
    F: Fn() + Send + Sync + 'static,
{
}
