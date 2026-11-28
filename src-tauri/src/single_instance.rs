#[cfg(windows)]
use std::ptr::null_mut;

use crate::logger;

#[cfg(windows)]
const MUTEX_NAME: &str = "Global\\SmartIDReader_SingleInstance";
#[cfg(windows)]
const PIPE_NAME: &str = "\\\\.\\pipe\\SmartIDReader_Pipe";

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Holds the Windows named mutex handle for the lifetime of the first instance.
pub struct InstanceGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for InstanceGuard {}
#[cfg(windows)]
unsafe impl Sync for InstanceGuard {}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if !self.handle.is_null() {
                windows_sys::Win32::System::Threading::ReleaseMutex(self.handle);
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

/// Attempts to acquire the global single-instance mutex.
/// Returns `Some(InstanceGuard)` if this is the first instance, or `None` if an
/// existing instance was detected and signaled to restore its window.
#[cfg(windows)]
pub fn acquire_or_signal() -> Option<InstanceGuard> {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = to_wide(MUTEX_NAME);
    unsafe {
        let handle = CreateMutexW(null_mut(), 1, name.as_ptr());
        if handle.is_null() {
            logger::info("App is already running (Mutex access denied). Signaling first instance and exiting.");
            signal_first_instance();
            return None;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            windows_sys::Win32::Foundation::CloseHandle(handle);
            logger::info("App is already running. Signaling first instance and exiting.");
            signal_first_instance();
            return None;
        }
        Some(InstanceGuard { handle })
    }
}

#[cfg(not(windows))]
pub fn acquire_or_signal() -> Option<InstanceGuard> {
    Some(InstanceGuard {})
}

#[cfg(windows)]
fn signal_first_instance() {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

    let pipe = to_wide(PIPE_NAME);
    unsafe {
        // Wait up to 800ms for the named pipe to become available, matching legacy C# Connect(800).
        let _ = WaitNamedPipeW(pipe.as_ptr(), 800);
        let handle = CreateFileW(
            pipe.as_ptr(),
            GENERIC_WRITE,
            0,
            null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            CloseHandle(handle);
        } else {
            logger::warn("Không thể gửi tín hiệu khôi phục cửa sổ qua Named Pipe");
        }
    }
}

/// Starts a background Named Pipe server on the first instance that allows Everyone
/// (even non-elevated secondary launches when the primary is elevated) to restore the window.
#[cfg(windows)]
pub fn start_pipe_server<F>(on_restore: F)
where
    F: Fn() + Send + Sync + 'static,
{
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    thread::spawn(move || {
        let pipe_name = to_wide(PIPE_NAME);
        // SDDL allowing Everyone (WD) Generic All access so non-admin processes can signal an admin instance.
        let sddl = to_wide("D:(A;;GA;;;WD)");

        loop {
            unsafe {
                let mut sd: PSECURITY_DESCRIPTOR = null_mut();
                let sd_ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    null_mut(),
                );

                let mut sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: if sd_ok != 0 { sd } else { null_mut() },
                    bInheritHandle: 0,
                };

                let pipe = CreateNamedPipeW(
                    pipe_name.as_ptr(),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_WAIT,
                    1,
                    0,
                    0,
                    0,
                    if sd_ok != 0 { &mut sa } else { null_mut() },
                );

                if !sd.is_null() {
                    LocalFree(sd as HLOCAL);
                }

                if pipe == INVALID_HANDLE_VALUE || pipe.is_null() {
                    logger::warn("Lỗi tạo Named Pipe Server");
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }

                let connected = ConnectNamedPipe(pipe, null_mut()) != 0
                    || GetLastError() == ERROR_PIPE_CONNECTED;

                if connected {
                    logger::info("Nhận kết nối từ instance thứ hai, phục hồi cửa sổ.");
                    on_restore();
                    DisconnectNamedPipe(pipe);
                }

                CloseHandle(pipe);
            }
        }
    });
}

#[cfg(not(windows))]
pub fn start_pipe_server<F>(_on_restore: F)
where
    F: Fn() + Send + Sync + 'static,
{
}
