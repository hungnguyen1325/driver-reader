use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

fn default_post_scan_key() -> String {
    "enter".to_string()
}

fn default_paste_delay_ms() -> u64 {
    150
}

fn default_enter_delay_ms() -> u64 {
    250
}

/// Application configuration persisted to `settings.setting`.
/// Uses PascalCase field names to stay compatible with the legacy C# JSON format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    pub port: String,
    pub vendor_id: String,
    pub product_id: String,
    pub device_name: String,
    pub serial_number: String,

    pub baud_rate: u32,
    pub data_bits: u8,
    pub parity: String,
    pub stop_bits: f32,
    pub encoding: String,

    pub start_with_windows: bool,
    pub auto_reconnect: bool,
    pub reconnect_interval_seconds: u64,

    #[serde(default = "default_true")]
    pub auto_paste: bool,
    #[serde(default = "default_post_scan_key")]
    pub post_scan_key: String,
    #[serde(default = "default_paste_delay_ms")]
    pub paste_delay_ms: u64,
    #[serde(default = "default_enter_delay_ms")]
    pub enter_delay_ms: u64,
    #[serde(default)]
    pub restore_clipboard: bool,
    #[serde(default)]
    pub deduplicate_seconds: u64,

    #[serde(default = "default_true")]
    pub filter_scale_ports: bool,
    #[serde(default)]
    pub excluded_ports: Vec<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            port: String::new(),
            vendor_id: String::new(),
            product_id: String::new(),
            device_name: String::new(),
            serial_number: String::new(),
            baud_rate: 9600,
            data_bits: 8,
            parity: "none".to_string(),
            stop_bits: 1.0,
            encoding: "utf8".to_string(),
            start_with_windows: false,
            auto_reconnect: true,
            reconnect_interval_seconds: 5,
            auto_paste: true,
            post_scan_key: "enter".to_string(),
            paste_delay_ms: 150,
            enter_delay_ms: 250,
            restore_clipboard: false,
            deduplicate_seconds: 0,
            filter_scale_ports: true,
            excluded_ports: Vec::new(),
        }
    }
}

/// Information about a detected serial/COM port.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortInfo {
    pub path: String,
    pub friendly_name: String,
    pub vendor_id: String,
    pub product_id: String,
    pub serial_number: String,
    pub display_name: String,
    #[serde(default)]
    pub is_scale: bool,
}

impl PortInfo {
    pub fn new(
        path: String,
        friendly_name: String,
        vendor_id: String,
        product_id: String,
        serial_number: String,
    ) -> Self {
        let display_name = if friendly_name.is_empty() {
            path.clone()
        } else {
            format!("{path} ({friendly_name})")
        };
        Self {
            path,
            friendly_name,
            vendor_id,
            product_id,
            serial_number,
            display_name,
            is_scale: false,
        }
    }
}

/// Current serial connection status shown in UI and system tray tooltip.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStatus {
    pub connected: bool,
    pub message: String,
}

/// Initial state payload returned to the React frontend on mount.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInitState {
    pub settings: AppSettings,
    pub ports: Vec<PortInfo>,
    pub status: ConnectionStatus,
    pub is_admin: bool,
    pub last_scan: Option<String>,
}

/// Settings update payload sent from the React frontend.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplySettingsPayload {
    pub port: String,
    pub baud_rate: u32,
    pub data_bits: u8,
    pub parity: String,
    pub stop_bits: f32,
    pub encoding: String,
    pub start_with_windows: bool,
    pub auto_paste: Option<bool>,
    pub post_scan_key: Option<String>,
    pub paste_delay_ms: Option<u64>,
    pub enter_delay_ms: Option<u64>,
    pub restore_clipboard: Option<bool>,
    pub deduplicate_seconds: Option<u64>,
    pub filter_scale_ports: Option<bool>,
}
