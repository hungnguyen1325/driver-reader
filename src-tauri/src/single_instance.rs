#[cfg(windows)]
use std::ptr::null_mut;
#[cfg(windows)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use crate::logger;

#[cfg(windows)]
const MUTEX_NAME: &str = "Global\\SmartIDReader_SingleInstance";
#[cfg(windows)]
const LOCAL_MUTEX_NAME: &str = "Local\\SmartIDReader_SingleInstance";
#[cfg(windows)]
const RELAUNCH_MUTEX_NAME: &str = "Local\\SmartIDReader_Relaunching";
#[cfg(windows)]
const PIPE_NAME: &str = "\\\\.\\pipe\\SmartIDReader_Pipe";

#[cfg(windows)]
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Builds a permissive Windows security descriptor (`Everyone` Generic All + Low Integrity Label)
/// so elevated and non-elevated instances in the user session share the same mutex/pipe cleanly.
#[cfg(windows)]
unsafe fn create_permissive_sd() -> windows_sys::Win32::Security::PSECURITY_DESCRIPTOR {
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;

    let sddl = to_wide("D:(A;;GA;;;WD)S:(ML;;NW;;;LW)");
    let mut sd: PSECURITY_DESCRIPTOR = null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            null_mut(),
        )
    };
    if ok != 0 { sd } else { null_mut() }
}

/// Holds the Windows named mutex handle for the lifetime of the instance.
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

#[cfg(windows)]
fn try_create_mutex(
    mutex_name: &str,
) -> Result<windows_sys::Win32::Foundation::HANDLE, u32> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HLOCAL, LocalFree,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = to_wide(mutex_name);
    unsafe {
        let sd = create_permissive_sd();
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let sa_ptr = if !sd.is_null() { &mut sa } else { null_mut() };
        let handle = CreateMutexW(sa_ptr, 1, name.as_ptr());
        let err = GetLastError();
        if !sd.is_null() {
            LocalFree(sd as HLOCAL);
        }

        if handle.is_null() {
            return Err(err);
        }
        if err == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return Err(ERROR_ALREADY_EXISTS);
        }
        Ok(handle)
    }
}

#[cfg(windows)]
fn is_relaunch_in_progress() -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenMutexW;

    // SYNCHRONIZE (0x0010_0000) is sufficient to probe existence.
    const SYNCHRONIZE_RIGHT: u32 = 0x0010_0000;
    let name = to_wide(RELAUNCH_MUTEX_NAME);
    unsafe {
        let handle = OpenMutexW(SYNCHRONIZE_RIGHT, 0, name.as_ptr());
        if !handle.is_null() {
            CloseHandle(handle);
            true
        } else {
            false
        }
    }
}

/// Acquires a short-lived mutex while spawning an elevated UAC child so rapid
/// double-clicks cannot spawn a second UAC prompt.
#[cfg(windows)]
pub fn acquire_relaunch_guard() -> Option<InstanceGuard> {
    try_create_mutex(RELAUNCH_MUTEX_NAME)
        .ok()
        .map(|handle| InstanceGuard { handle })
}

#[cfg(not(windows))]
pub fn acquire_relaunch_guard() -> Option<InstanceGuard> {
    None
}

/// Attempts to acquire the global single-instance mutex.
/// When `wait_for_relaunch` is true (elevated child spawned by non-admin parent),
/// briefly waits for the parent to drop its guard before deciding another instance is active.
/// Returns `Some(InstanceGuard)` if this is the sole active instance, or `None` otherwise.
#[cfg(windows)]
pub fn acquire_or_signal(wait_for_relaunch: bool) -> Option<InstanceGuard> {
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};

    if !wait_for_relaunch && is_relaunch_in_progress() {
        logger::info("App is currently elevating (relaunch in progress). Exiting duplicate launch.");
        return None;
    }

    let deadline = if wait_for_relaunch {
        Instant::now() + Duration::from_secs(2)
    } else {
        Instant::now()
    };

    loop {
        match try_create_mutex(MUTEX_NAME) {
            Ok(handle) => return Some(InstanceGuard { handle }),
            Err(ERROR_ALREADY_EXISTS) => {
                if wait_for_relaunch && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                logger::info("App is already running. Signaling first instance and exiting.");
                signal_first_instance();
                return None;
            }
            Err(ERROR_ACCESS_DENIED) => {
                // If an elevated instance owns the pipe, signal it and exit.
                // Otherwise (standard user without SeCreateGlobalPrivilege), fall back to Local\.
                if signal_first_instance() {
                    logger::info(
                        "App is already running (Mutex access denied). Signaled first instance and exiting.",
                    );
                    return None;
                }
                match try_create_mutex(LOCAL_MUTEX_NAME) {
                    Ok(handle) => return Some(InstanceGuard { handle }),
                    Err(_) => {
                        if wait_for_relaunch && Instant::now() < deadline {
                            thread::sleep(Duration::from_millis(50));
                            continue;
                        }
                        logger::info("App is already running (Local mutex). Exiting.");
                        let _ = signal_first_instance();
                        return None;
                    }
                }
            }
            Err(err) => {
                logger::warn(format!("CreateMutexW failed with code {err}, falling back to Local mutex."));
                match try_create_mutex(LOCAL_MUTEX_NAME) {
                    Ok(handle) => return Some(InstanceGuard { handle }),
                    Err(_) => {
                        let _ = signal_first_instance();
                        return None;
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn acquire_or_signal(_wait_for_relaunch: bool) -> Option<InstanceGuard> {
    Some(InstanceGuard {})
}

#[cfg(windows)]
fn signal_first_instance() -> bool {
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
            true
        } else {
            logger::warn("Không thể gửi tín hiệu khôi phục cửa sổ qua Named Pipe");
            false
        }
    }
}

/// Handle to the Named Pipe server so it can be started early during boot and bound
/// to the Tauri restore callback as soon as setup completes.
#[cfg(windows)]
pub struct PipeServerHandle {
    callback: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    pending_restore: Arc<AtomicBool>,
}

#[cfg(windows)]
impl PipeServerHandle {
    pub fn attach_restore<F>(&self, on_restore: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        let had_pending = self.pending_restore.swap(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.callback.lock() {
            *guard = Some(Box::new(on_restore));
            if had_pending && let Some(cb) = guard.as_ref() {
                cb();
            }
        }
    }
}

#[cfg(not(windows))]
pub struct PipeServerHandle;

#[cfg(not(windows))]
impl PipeServerHandle {
    pub fn attach_restore<F>(&self, _on_restore: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
    }
}

/// Starts the background Named Pipe server immediately so any secondary launch—even
/// during early startup—can signal this instance to restore its window.
#[cfg(windows)]
pub fn start_pipe_server() -> PipeServerHandle {
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, GetLastError, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_BYTE,
        PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    let callback: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = Arc::new(Mutex::new(None));
    let pending_restore = Arc::new(AtomicBool::new(false));
    let cb_clone = callback.clone();
    let pending_clone = pending_restore.clone();

    thread::spawn(move || {
        let pipe_name = to_wide(PIPE_NAME);

        loop {
            unsafe {
                let sd = create_permissive_sd();
                let mut sa = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: sd,
                    bInheritHandle: 0,
                };

                let pipe = CreateNamedPipeW(
                    pipe_name.as_ptr(),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    0,
                    0,
                    if !sd.is_null() { &mut sa } else { null_mut() },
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
                    if let Ok(guard) = cb_clone.lock() {
                        if let Some(cb) = guard.as_ref() {
                            cb();
                        } else {
                            pending_clone.store(true, Ordering::SeqCst);
                        }
                    }
                    DisconnectNamedPipe(pipe);
                }

                CloseHandle(pipe);
            }
        }
    });

    PipeServerHandle {
        callback,
        pending_restore,
    }
}

#[cfg(not(windows))]
pub fn start_pipe_server() -> PipeServerHandle {
    PipeServerHandle
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::Foundation::ERROR_ALREADY_EXISTS;

    #[test]
    fn named_mutex_blocks_duplicate_until_dropped() {
        let test_mutex = format!(
            "Local\\SmartIDReader_Test_{}",
            std::process::id()
        );
        let h1 = try_create_mutex(&test_mutex).expect("first mutex acquire should succeed");
        let guard = InstanceGuard { handle: h1 };

        // Second acquisition while guard is alive must fail with ERROR_ALREADY_EXISTS.
        assert_eq!(try_create_mutex(&test_mutex), Err(ERROR_ALREADY_EXISTS));

        // After dropping guard, the mutex can be acquired again.
        drop(guard);
        let h2 = try_create_mutex(&test_mutex).expect("mutex should be re-acquirable after drop");
        drop(InstanceGuard { handle: h2 });
    }
}
