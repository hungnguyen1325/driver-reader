use std::fs;
use std::path::PathBuf;

use crate::logger;
use crate::models::AppSettings;

const SETTINGS_FILE: &str = "settings.setting";

pub fn portable_settings_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    exe_dir.join(SETTINGS_FILE)
}

pub fn local_app_data_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SmartIDReader")
}

pub fn fallback_settings_path() -> PathBuf {
    local_app_data_dir().join(SETTINGS_FILE)
}

fn is_writable_location(path: &PathBuf) -> bool {
    if path.exists() {
        return fs::OpenOptions::new().write(true).open(path).is_ok();
    }
    if let Some(parent) = path.parent() {
        let probe = parent.join(".smartid_write_probe");
        if fs::write(&probe, b"").is_ok() {
            let _ = fs::remove_file(&probe);
            return true;
        }
    }
    false
}

fn read_settings_file(path: &PathBuf) -> Option<AppSettings> {
    if !path.exists() {
        return None;
    }
    match fs::read_to_string(path) {
        Ok(raw) => {
            let trimmed = raw.trim_start_matches('\u{FEFF}').trim();
            match serde_json::from_str::<AppSettings>(trimmed) {
                Ok(parsed) => Some(parsed),
                Err(err) => {
                    logger::error(format!(
                        "Không đọc được {}: {err}",
                        path.display()
                    ));
                    None
                }
            }
        }
        Err(err) => {
            logger::error(format!("Không đọc được {}: {err}", path.display()));
            None
        }
    }
}

pub fn load() -> AppSettings {
    let fallback = fallback_settings_path();
    let portable = portable_settings_path();

    // Prefer fallback if portable folder is read-only and user already saved settings in LocalAppData.
    if fallback.exists()
        && !is_writable_location(&portable)
        && let Some(cfg) = read_settings_file(&fallback)
    {
        return cfg;
    }

    if let Some(cfg) = read_settings_file(&portable) {
        return cfg;
    }

    if let Some(cfg) = read_settings_file(&fallback) {
        return cfg;
    }

    AppSettings::default()
}

pub fn save(settings: &AppSettings) {
    let json = match serde_json::to_string_pretty(settings) {
        Ok(j) => j,
        Err(err) => {
            logger::error(format!("Lỗi serialize settings.setting: {err}"));
            return;
        }
    };

    let portable = portable_settings_path();
    if is_writable_location(&portable) && fs::write(&portable, json.as_bytes()).is_ok() {
        return;
    }

    let fallback = fallback_settings_path();
    if let Some(parent) = fallback.parent()
        && let Err(err) = fs::create_dir_all(parent)
    {
        logger::error(format!("Không tạo được thư mục cấu hình: {err}"));
        return;
    }

    if let Err(err) = fs::write(&fallback, json.as_bytes()) {
        logger::error(format!(
            "Không ghi được cấu hình tại {}: {err}",
            fallback.display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_legacy_csharp_settings_json() {
        let legacy_json = "\u{FEFF}{\"AutoReconnect\":true,\"BaudRate\":115200,\"DataBits\":8,\"DeviceName\":\"USB-SERIAL CH340\",\"Encoding\":\"utf8\",\"Parity\":\"none\",\"Port\":\"COM3\",\"ProductId\":\"7523\",\"ReconnectIntervalSeconds\":5,\"StartWithWindows\":true,\"StopBits\":1,\"VendorId\":\"1A86\"}";
        let parsed: AppSettings =
            serde_json::from_str(legacy_json.trim_start_matches('\u{FEFF}')).unwrap();
        assert_eq!(parsed.port, "COM3");
        assert_eq!(parsed.vendor_id, "1A86");
        assert_eq!(parsed.product_id, "7523");
        assert_eq!(parsed.device_name, "USB-SERIAL CH340");
        assert_eq!(parsed.baud_rate, 115200);
        assert!(parsed.start_with_windows);
        // New fields fall back cleanly to defaults when absent in legacy files.
        assert!(parsed.auto_paste);
        assert_eq!(parsed.post_scan_key, "enter");
        assert_eq!(parsed.paste_delay_ms, 150);
        assert_eq!(parsed.enter_delay_ms, 250);
        assert!(!parsed.restore_clipboard);
        assert_eq!(parsed.deduplicate_seconds, 0);
    }
}
