use std::fs;
use std::path::Path;
use std::process::Command;

use crate::admin;
use crate::logger;

const TASK_NAME: &str = "SmartIDReader";
const LEGACY_RUN_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn normalize_exe_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}

fn build_task_xml(
    exe_path: &str,
    user_id: &str,
    author: &str,
    highest_available: bool,
) -> String {
    let exe_dir = Path::new(exe_path)
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("");
    let run_level = if highest_available {
        "HighestAvailable"
    } else {
        "LeastPrivilege"
    };

    let user_id_tag = if user_id.is_empty() {
        String::new()
    } else {
        format!("\n      <UserId>{}</UserId>", escape_xml(user_id))
    };

    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>{author}</Author>
    <Description>SmartID Reader - khởi động cùng Windows</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>{user_id_tag}
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">{user_id_tag}
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>{run_level}</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>--hidden</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>"#,
        author = escape_xml(author),
        user_id_tag = user_id_tag,
        run_level = run_level,
        exe = escape_xml(exe_path),
        dir = escape_xml(exe_dir),
    )
}

fn run_schtasks(args: &[&str], log_errors: bool) -> bool {
    let mut cmd = Command::new("schtasks.exe");
    cmd.args(args);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    match cmd.output() {
        Ok(output) => {
            if log_errors && !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if !stderr.is_empty() {
                    logger::warn(format!(
                        "schtasks exit={:?}: {stderr}",
                        output.status.code()
                    ));
                }
            }
            output.status.success()
        }
        Err(err) => {
            if log_errors {
                logger::error(format!("Lỗi thực thi schtasks: {err}"));
            }
            false
        }
    }
}

fn try_create_scheduled_task(
    exe_str: &str,
    user_id: &str,
    author: &str,
    highest_available: bool,
) -> bool {
    let tmp_xml = std::env::temp_dir().join(format!("{TASK_NAME}_task.xml"));
    let xml = build_task_xml(exe_str, user_id, author, highest_available);

    // Task Scheduler requires UTF-16LE with BOM when encoding="UTF-16" is declared.
    let mut bytes = Vec::with_capacity(2 + xml.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in xml.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }

    if let Err(err) = fs::write(&tmp_xml, &bytes) {
        logger::error(format!("Không ghi được file XML tạm cho Task Scheduler: {err}"));
        return false;
    }

    let tmp_str = tmp_xml.to_string_lossy().to_string();
    let ok = run_schtasks(&["/Create", "/TN", TASK_NAME, "/XML", &tmp_str, "/F"], true);
    let _ = fs::remove_file(&tmp_xml);
    ok
}

fn set_hkcu_run_entry(exe_str: &str) -> bool {
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.create_subkey(LEGACY_RUN_PATH) {
            Ok((key, _)) => {
                let value = format!("\"{exe_str}\" --hidden");
                match key.set_value(TASK_NAME, &value) {
                    Ok(()) => true,
                    Err(err) => {
                        logger::error(format!("Không ghi được HKCU Run: {err}"));
                        false
                    }
                }
            }
            Err(err) => {
                logger::error(format!("Không mở được HKCU Run: {err}"));
                false
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = exe_str;
        false
    }
}

fn clean_run_registry() {
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WRITE};

        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let hkey = RegKey::predef(root);
            if let Ok(key) = hkey.open_subkey_with_flags(LEGACY_RUN_PATH, KEY_WRITE) {
                let _ = key.delete_value(TASK_NAME);
            }
        }
    }
}

pub fn set_auto_start(enabled: bool) {
    if enabled {
        let Ok(exe) = std::env::current_exe() else {
            logger::warn("Không lấy được đường dẫn exe, bỏ qua SetAutoStart.");
            return;
        };
        let exe_str = normalize_exe_path(&exe);
        let author = admin::current_user_account();
        let user_id = admin::current_user_sid().unwrap_or_else(|| author.clone());
        let is_admin = admin::is_running_as_admin();

        let task_ok = if is_admin {
            try_create_scheduled_task(&exe_str, &user_id, &author, true)
                || try_create_scheduled_task(&exe_str, &user_id, &author, false)
        } else {
            try_create_scheduled_task(&exe_str, &user_id, &author, false)
        };

        if task_ok {
            // Remove Run registry entries so Windows does not start a second copy at logon.
            clean_run_registry();
            logger::info(format!(
                "Đã tạo scheduled task '{TASK_NAME}' thành công (admin={is_admin})."
            ));
        } else if set_hkcu_run_entry(&exe_str) {
            logger::info(
                "Task Scheduler không khả dụng, đã cấu hình khởi động cùng Windows qua Registry HKCU Run.",
            );
        } else {
            logger::warn(format!("Cấu hình tự khởi động '{TASK_NAME}' thất bại."));
        }
    } else {
        clean_run_registry();
        if run_schtasks(&["/Query", "/TN", TASK_NAME], false) {
            let ok = run_schtasks(&["/Delete", "/TN", TASK_NAME, "/F"], true);
            logger::info(format!("Đã xóa scheduled task '{TASK_NAME}': {ok}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn build_task_xml_escapes_special_chars_and_includes_user_id() {
        let xml = build_task_xml(
            r"C:\Program Files\Smart&ID\SmartIDReader.exe",
            "S-1-5-21-1000-1001",
            r"DOMAIN\user",
            true,
        );
        assert!(xml.contains("Smart&amp;ID\\SmartIDReader.exe"));
        assert!(xml.contains("<UserId>S-1-5-21-1000-1001</UserId>"));
        assert!(xml.contains("<Arguments>--hidden</Arguments>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<StartWhenAvailable>true</StartWhenAvailable>"));
    }

    #[test]
    fn build_task_xml_supports_least_privilege_for_standard_users() {
        let xml = build_task_xml(
            r"C:\SmartIDReader\SmartIDReader.exe",
            "S-1-5-21-1000-1002",
            r"AzureAD\User",
            false,
        );
        assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(xml.contains("<Author>AzureAD\\User</Author>"));
    }

    #[test]
    fn normalize_exe_path_strips_verbatim_prefix() {
        let p = PathBuf::from(r"\\?\C:\Program Files\SmartIDReader\app.exe");
        assert_eq!(
            normalize_exe_path(&p),
            r"C:\Program Files\SmartIDReader\app.exe"
        );
    }
}
