use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serialport::{DataBits, Parity, SerialPortType, StopBits};
use tauri::{AppHandle, Emitter};

use crate::keyboard::{self, ScanPasteOptions};
use crate::logger;
use crate::models::{AppSettings, ConnectionStatus, PortInfo};
use crate::settings;

type StatusCallback = Arc<dyn Fn(ConnectionStatus) + Send + Sync>;

const SCALE_STREAK_THRESHOLD: u32 = 3;
const SCALE_STREAK_MIN_SPAN: Duration = Duration::from_millis(150);
const SCALE_STREAK_WINDOW: Duration = Duration::from_secs(4);

#[derive(Default)]
struct ScaleStreak {
    port: String,
    count: u32,
    started_at: Option<Instant>,
}

impl ScaleStreak {
    fn reset(&mut self) {
        self.port.clear();
        self.count = 0;
        self.started_at = None;
    }

    /// Records a scale-like frame at `now` and returns `(count, should_mark_port_as_scale)`.
    /// Requires at least `SCALE_STREAK_THRESHOLD` consecutive frames spread over at least
    /// `SCALE_STREAK_MIN_SPAN` within `SCALE_STREAK_WINDOW` so a single multi-line scan
    /// or isolated barcode never blacklists the scanner port.
    fn record_at(&mut self, port_name: &str, now: Instant) -> (u32, bool) {
        let expired = self
            .started_at
            .map(|start| now.saturating_duration_since(start) > SCALE_STREAK_WINDOW)
            .unwrap_or(true);

        if !self.port.eq_ignore_ascii_case(port_name) || expired {
            self.port = port_name.to_string();
            self.count = 1;
            self.started_at = Some(now);
            return (1, false);
        }

        self.count += 1;
        let span = self
            .started_at
            .map(|start| now.saturating_duration_since(start))
            .unwrap_or_default();
        let should_mark = self.count >= SCALE_STREAK_THRESHOLD && span >= SCALE_STREAK_MIN_SPAN;
        (self.count, should_mark)
    }
}

struct ActivePort {
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    port_name: String,
}

struct ServiceInner {
    cfg: AppSettings,
    status: ConnectionStatus,
    active: Option<ActivePort>,
    sibling_ports: Vec<String>,
    detected_scale_ports: Vec<String>,
    scale_streak: ScaleStreak,
    last_scan: Option<String>,
    last_scan_at: Option<Instant>,
    manual_disconnect: bool,
    reconnect_pending: bool,
    last_reconnect_attempt: Option<Instant>,
    disposed: bool,
}

#[derive(Clone)]
pub struct SerialPortService {
    inner: Arc<Mutex<ServiceInner>>,
    wakeup: Arc<(Mutex<bool>, Condvar)>,
    app: Arc<Mutex<Option<AppHandle>>>,
    status_cb: Arc<Mutex<Option<StatusCallback>>>,
}

impl SerialPortService {
    pub fn new(initial_settings: AppSettings) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ServiceInner {
                cfg: initial_settings,
                status: ConnectionStatus {
                    connected: false,
                    message: "Đang kết nối...".to_string(),
                },
                active: None,
                sibling_ports: Vec::new(),
                detected_scale_ports: Vec::new(),
                scale_streak: ScaleStreak::default(),
                last_scan: None,
                last_scan_at: None,
                manual_disconnect: false,
                reconnect_pending: false,
                last_reconnect_attempt: None,
                disposed: false,
            })),
            wakeup: Arc::new((Mutex::new(false), Condvar::new())),
            app: Arc::new(Mutex::new(None)),
            status_cb: Arc::new(Mutex::new(None)),
        }
    }

    pub fn attach_app<F>(&self, app: AppHandle, on_status: F)
    where
        F: Fn(ConnectionStatus) + Send + Sync + 'static,
    {
        if let Ok(mut g) = self.app.lock() {
            *g = Some(app);
        }
        if let Ok(mut g) = self.status_cb.lock() {
            *g = Some(Arc::new(on_status));
        }
    }

    pub fn start_monitor_loop(&self) {
        let svc = self.clone();
        thread::spawn(move || {
            let mut last_ports_key = String::new();
            loop {
                {
                    let guard = svc.inner.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.disposed {
                        break;
                    }
                }

                // Wait up to 3 seconds or until notified by WM_DEVICECHANGE / state change.
                let (lock, cvar) = &*svc.wakeup;
                let mut signaled = lock.lock().unwrap_or_else(|p| p.into_inner());
                if !*signaled {
                    let (guard, _) = cvar
                        .wait_timeout(signaled, Duration::from_secs(3))
                        .unwrap_or_else(|p| p.into_inner());
                    signaled = guard;
                }
                *signaled = false;
                drop(signaled);

                {
                    let guard = svc.inner.lock().unwrap_or_else(|p| p.into_inner());
                    if guard.disposed {
                        break;
                    }
                }

                let ports = svc.list_ports_annotated();
                let key = ports
                    .iter()
                    .map(|p| {
                        format!(
                            "{}|{}|{}|{}",
                            p.path, p.vendor_id, p.product_id, p.is_scale
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(";");
                if key != last_ports_key {
                    last_ports_key = key;
                    svc.emit_ports(&ports);
                }

                svc.check_connection_health_with_ports(&ports);
            }
        });
    }

    pub fn notify_hardware_change(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.last_reconnect_attempt = None;
        }
        let (lock, cvar) = &*self.wakeup;
        if let Ok(mut signaled) = lock.lock() {
            *signaled = true;
            cvar.notify_all();
        }
    }

    pub fn get_status(&self) -> ConnectionStatus {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .status
            .clone()
    }

    pub fn get_settings(&self) -> AppSettings {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cfg
            .clone()
    }

    pub fn get_last_scan(&self) -> Option<String> {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last_scan
            .clone()
    }

    pub fn set_auto_paste(&self, enabled: bool) -> AppSettings {
        let updated = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.cfg.auto_paste = enabled;
            guard.cfg.clone()
        };
        settings::save(&updated);
        self.emit_settings(&updated);
        logger::info(if enabled {
            "Đã tiếp tục tự động dán dữ liệu quét."
        } else {
            "Đã tạm dừng tự động dán dữ liệu quét."
        });
        updated
    }

    pub fn reconnect(&self) {
        let cfg = self.get_settings();
        self.connect(cfg);
    }

    pub fn update_scan_settings(&self, next: AppSettings) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.cfg.start_with_windows = next.start_with_windows;
        guard.cfg.auto_paste = next.auto_paste;
        guard.cfg.post_scan_key = next.post_scan_key;
        guard.cfg.paste_delay_ms = next.paste_delay_ms;
        guard.cfg.enter_delay_ms = next.enter_delay_ms;
        guard.cfg.restore_clipboard = next.restore_clipboard;
        guard.cfg.deduplicate_seconds = next.deduplicate_seconds;
        guard.cfg.filter_scale_ports = next.filter_scale_ports;
    }

    pub fn list_ports_annotated(&self) -> Vec<PortInfo> {
        self.annotate_ports(Self::list_ports())
    }

    fn annotate_ports(&self, mut ports: Vec<PortInfo>) -> Vec<PortInfo> {
        let (excluded, detected, filter_enabled) = {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            (
                guard.cfg.excluded_ports.clone(),
                guard.detected_scale_ports.clone(),
                guard.cfg.filter_scale_ports,
            )
        };

        for p in &mut ports {
            p.is_scale = filter_enabled
                && (excluded.iter().any(|e| e.eq_ignore_ascii_case(&p.path))
                    || detected.iter().any(|d| d.eq_ignore_ascii_case(&p.path)));
        }
        ports
    }

    pub fn set_port_excluded(&self, port_path: &str, excluded: bool) -> AppSettings {
        let trimmed = port_path.trim();
        let (updated, should_reconnect) = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if excluded {
                if !trimmed.is_empty()
                    && !guard
                        .cfg
                        .excluded_ports
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(trimmed))
                {
                    guard.cfg.excluded_ports.push(trimmed.to_string());
                }
                if !trimmed.is_empty()
                    && !guard
                        .detected_scale_ports
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(trimmed))
                {
                    guard.detected_scale_ports.push(trimmed.to_string());
                }
            } else {
                guard
                    .cfg
                    .excluded_ports
                    .retain(|p| !p.eq_ignore_ascii_case(trimmed));
                guard
                    .detected_scale_ports
                    .retain(|p| !p.eq_ignore_ascii_case(trimmed));
            }

            let was_selected = !trimmed.is_empty()
                && guard.cfg.port.eq_ignore_ascii_case(trimmed)
                && excluded;
            let was_active = !trimmed.is_empty()
                && guard
                    .active
                    .as_ref()
                    .map(|a| a.port_name.eq_ignore_ascii_case(trimmed))
                    .unwrap_or(false)
                && excluded;

            if was_selected {
                guard.cfg.port.clear();
                guard.cfg.vendor_id.clear();
                guard.cfg.product_id.clear();
                guard.cfg.device_name.clear();
                guard.cfg.serial_number.clear();
            }

            (guard.cfg.clone(), was_selected || was_active)
        };

        settings::save(&updated);
        self.emit_settings(&updated);
        let annotated = self.list_ports_annotated();
        self.emit_ports(&annotated);

        if excluded {
            logger::info(format!("Đã loại trừ cổng cân: {trimmed}"));
        } else {
            logger::info(format!("Đã bỏ lọc cổng: {trimmed}"));
        }

        if should_reconnect {
            let svc = self.clone();
            let cfg = updated.clone();
            thread::spawn(move || svc.connect(cfg));
        }
        updated
    }

    pub fn probe_and_filter_ports(&self) -> Vec<PortInfo> {
        let cfg = self.get_settings();
        let active_port = {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.active.as_ref().map(|a| a.port_name.clone())
        };
        let ports = self.list_ports_annotated();

        logger::info("Đang dò lọc cổng cân trên các cổng COM khả dụng...");
        for p in &ports {
            if p.is_scale {
                continue;
            }
            if active_port
                .as_deref()
                .map(|a| a.eq_ignore_ascii_case(&p.path))
                .unwrap_or(false)
            {
                continue;
            }
            if let ProbeOutcome::ScaleDetected(sample) = probe_port_is_scale(&p.path, &cfg) {
                self.mark_port_as_scale(&p.path, &sample, false);
            }
        }

        let updated_ports = self.list_ports_annotated();
        self.emit_ports(&updated_ports);
        logger::info("Hoàn tất dò lọc cổng cân.");
        updated_ports
    }

    fn mark_port_as_scale(&self, port_path: &str, sample: &str, clear_if_selected: bool) {
        let updated_cfg = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !guard
                .detected_scale_ports
                .iter()
                .any(|p| p.eq_ignore_ascii_case(port_path))
            {
                guard.detected_scale_ports.push(port_path.to_string());
            }
            if !guard
                .cfg
                .excluded_ports
                .iter()
                .any(|p| p.eq_ignore_ascii_case(port_path))
            {
                guard.cfg.excluded_ports.push(port_path.to_string());
            }
            if clear_if_selected && guard.cfg.port.eq_ignore_ascii_case(port_path) {
                guard.cfg.port.clear();
                guard.cfg.vendor_id.clear();
                guard.cfg.product_id.clear();
                guard.cfg.device_name.clear();
                guard.cfg.serial_number.clear();
            }
            guard.cfg.clone()
        };

        logger::warn(format!(
            "Phát hiện cổng cân trên {port_path} (dữ liệu: '{sample}') -> tự động loại bỏ khỏi danh sách đầu đọc."
        ));
        settings::save(&updated_cfg);
        self.emit_settings(&updated_cfg);
        let annotated = self.list_ports_annotated();
        self.emit_ports(&annotated);
    }

    pub fn is_connected(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active
            .is_some()
    }

    pub fn list_ports() -> Vec<PortInfo> {
        let mut list = match serialport::available_ports() {
            Ok(ports) => ports
                .into_iter()
                .map(|p| {
                    let path = p.port_name;
                    match p.port_type {
                        SerialPortType::UsbPort(usb) => {
                            let raw_name = usb
                                .product
                                .or(usb.manufacturer)
                                .unwrap_or_default();
                            let friendly = strip_com_suffix(&path, &raw_name);
                            PortInfo::new(
                                path,
                                friendly,
                                format!("{:04X}", usb.vid),
                                format!("{:04X}", usb.pid),
                                usb.serial_number.unwrap_or_default(),
                            )
                        }
                        _ => PortInfo::new(
                            path,
                            String::new(),
                            String::new(),
                            String::new(),
                            String::new(),
                        ),
                    }
                })
                .collect::<Vec<_>>(),
            Err(err) => {
                logger::warn(format!("Liệt kê cổng COM thất bại: {err}"));
                Vec::new()
            }
        };

        list.sort_by_key(|a| com_sort_key(&a.path));
        list
    }

    pub fn connect(&self, mut config: AppSettings) {
        self.close_port_internal();

        if !config_has_device(&config) {
            {
                let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.cfg = config;
                guard.sibling_ports.clear();
                guard.manual_disconnect = false;
                guard.reconnect_pending = false;
            }
            self.raise_status(false, "Chưa chọn cổng kết nối");
            return;
        }

        let ports = self.list_ports_annotated();
        let prev_siblings = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            if !config.port.is_empty() && config.port != guard.cfg.port {
                guard.sibling_ports.clear();
            }
            guard.sibling_ports.clone()
        };

        let mut target_port = String::new();

        if let Some(m) = resolve_target_port(&ports, &config, &prev_siblings) {
            target_port = m.path.clone();
            let dev_label = if m.friendly_name.is_empty() {
                config.device_name.clone()
            } else {
                m.friendly_name.clone()
            };
            logger::info(format!(
                "Tìm thấy thiết bị '{dev_label}' tại cổng: {target_port}"
            ));
            let mut changed = false;
            if !config.port.eq_ignore_ascii_case(&m.path) {
                config.port = m.path.clone();
                changed = true;
            }
            if config.vendor_id.is_empty() && !m.vendor_id.is_empty() {
                config.vendor_id = m.vendor_id.clone();
                changed = true;
            }
            if config.product_id.is_empty() && !m.product_id.is_empty() {
                config.product_id = m.product_id.clone();
                changed = true;
            }
            if config.device_name.is_empty() && !m.friendly_name.is_empty() {
                config.device_name = m.friendly_name.clone();
                changed = true;
            }
            if config.serial_number.is_empty() && !m.serial_number.is_empty() {
                config.serial_number = m.serial_number.clone();
                changed = true;
            }
            if changed {
                settings::save(&config);
                self.emit_settings(&config);
            }
        }

        if target_port.is_empty() {
            {
                let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.cfg = config.clone();
                guard.manual_disconnect = false;
                guard.reconnect_pending = config.auto_reconnect;
                guard.last_reconnect_attempt = Some(Instant::now());
            }
            self.raise_status(false, "Không tìm thấy thiết bị đã cấu hình");
            return;
        }

        // Remember sibling ports sharing the same VID/PID or device name so unplugging
        // the selected port won't accidentally jump to another identical device.
        let siblings = collect_sibling_ports(&ports, &target_port, &config);

        let label = if !config.device_name.is_empty() {
            format!("{target_port} ({})", config.device_name)
        } else {
            target_port.clone()
        };

        self.raise_status(false, format!("Đang kết nối {label}..."));

        match open_configured_port(&target_port, &config) {
            Ok(port) => {
                let stop_flag = Arc::new(AtomicBool::new(false));
                let thread_stop = stop_flag.clone();
                let svc = self.clone();
                let encoding = config.encoding.clone();
                let port_name_clone = target_port.clone();

                let handle = thread::spawn(move || {
                    Self::reader_loop(svc, port, port_name_clone, encoding, thread_stop);
                });

                {
                    let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                    guard.cfg = config;
                    guard.sibling_ports = siblings;
                    guard.manual_disconnect = false;
                    guard.reconnect_pending = false;
                    guard.active = Some(ActivePort {
                        stop_flag,
                        handle: Some(handle),
                        port_name: target_port.clone(),
                    });
                }

                self.raise_status(true, format!("Đã kết nối {label}"));
                logger::info(format!("Connected to {target_port}"));
            }
            Err(err) => {
                logger::error(format!("Lỗi mở cổng {target_port}: {err}"));
                {
                    let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                    guard.cfg = config.clone();
                    guard.manual_disconnect = false;
                    guard.reconnect_pending = config.auto_reconnect;
                    guard.last_reconnect_attempt = Some(Instant::now());
                }
                self.raise_status(false, format!("Lỗi kết nối: {err}"));
            }
        }
    }

    pub fn disconnect(&self) {
        self.close_port_internal();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.manual_disconnect = true;
            guard.reconnect_pending = false;
        }
        self.raise_status(false, "Đã ngắt kết nối");
    }

    pub fn dispose(&self) {
        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.disposed = true;
            guard.reconnect_pending = false;
        }
        self.notify_hardware_change();
        self.close_port_internal();
    }

    fn close_port_internal(&self) {
        let active = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.scale_streak.reset();
            guard.active.take()
        };
        if let Some(mut ap) = active {
            ap.stop_flag.store(true, Ordering::SeqCst);
            if let Some(handle) = ap.handle.take()
                && handle.thread().id() != thread::current().id()
            {
                let _ = handle.join();
            }
        }
    }

    fn reader_loop(
        svc: SerialPortService,
        mut port: Box<dyn serialport::SerialPort>,
        port_name: String,
        encoding: String,
        stop_flag: Arc<AtomicBool>,
    ) {
        let mut buf = [0u8; 8192];
        let mut pending_bytes: Vec<u8> = Vec::with_capacity(1024);
        let mut last_chunk_at: Option<Instant> = None;

        while !stop_flag.load(Ordering::SeqCst) {
            match port.read(&mut buf) {
                Ok(n) if n > 0 => {
                    pending_bytes.extend_from_slice(&buf[..n]);
                    last_chunk_at = Some(Instant::now());

                    if let Some(lines) = drain_complete_lines(&mut pending_bytes, &encoding) {
                        for line in lines {
                            if Self::flush_text(&svc, &port_name, &line) {
                                return;
                            }
                        }
                        if pending_bytes.is_empty() {
                            last_chunk_at = None;
                        }
                    }
                }
                Ok(_) => {}
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::TimedOut
                        || e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::Interrupted =>
                {
                    if let Some(ts) = last_chunk_at
                        && ts.elapsed() >= Duration::from_millis(120)
                        && !pending_bytes.is_empty()
                    {
                        let text = decode_bytes(&pending_bytes, &encoding);
                        pending_bytes.clear();
                        last_chunk_at = None;
                        if Self::flush_text(&svc, &port_name, &text) {
                            break;
                        }
                    }
                }
                Err(err) => {
                    if stop_flag.load(Ordering::SeqCst) {
                        break;
                    }
                    logger::error(format!("Serial hardware error: {err}"));
                    {
                        let mut guard = svc.inner.lock().unwrap_or_else(|p| p.into_inner());
                        if let Some(ap) = guard.active.as_ref()
                            && Arc::ptr_eq(&ap.stop_flag, &stop_flag)
                        {
                            guard.active = None;
                        }
                        guard.reconnect_pending = guard.cfg.auto_reconnect && !guard.manual_disconnect;
                        guard.last_reconnect_attempt = Some(Instant::now());
                    }
                    svc.raise_status(false, format!("Lỗi phần cứng: {err}"));
                    break;
                }
            }
        }
    }

    /// Returns `true` if the port was classified as a scale and reading should stop.
    fn flush_text(svc: &SerialPortService, port_name: &str, raw_text: &str) -> bool {
        let data = raw_text.trim().to_string();
        if data.is_empty() {
            return false;
        }

        enum FlushDecision {
            ScaleSuppressed { count: u32 },
            ScaleConfirmed,
            Duplicate { dedup_secs: u64 },
            Deliver { auto_paste: bool, paste_opts: ScanPasteOptions },
        }

        let decision = {
            let mut guard = svc.inner.lock().unwrap_or_else(|p| p.into_inner());
            if guard.cfg.filter_scale_ports && looks_like_scale_data(&data) {
                let (count, should_mark) = guard.scale_streak.record_at(port_name, Instant::now());
                if should_mark {
                    guard.scale_streak.reset();
                    FlushDecision::ScaleConfirmed
                } else {
                    FlushDecision::ScaleSuppressed { count }
                }
            } else {
                guard.scale_streak.reset();

                let dedup_secs = guard.cfg.deduplicate_seconds;
                let is_duplicate = dedup_secs > 0
                    && guard.last_scan.as_deref() == Some(data.as_str())
                    && guard
                        .last_scan_at
                        .map(|t| t.elapsed() < Duration::from_secs(dedup_secs))
                        .unwrap_or(false);

                if !is_duplicate {
                    guard.last_scan = Some(data.clone());
                    guard.last_scan_at = Some(Instant::now());
                }

                if is_duplicate {
                    FlushDecision::Duplicate { dedup_secs }
                } else {
                    FlushDecision::Deliver {
                        auto_paste: guard.cfg.auto_paste,
                        paste_opts: ScanPasteOptions {
                            post_scan_key: guard.cfg.post_scan_key.clone(),
                            paste_delay_ms: guard.cfg.paste_delay_ms,
                            enter_delay_ms: guard.cfg.enter_delay_ms,
                            restore_clipboard: guard.cfg.restore_clipboard,
                        },
                    }
                }
            }
        };

        match decision {
            FlushDecision::ScaleConfirmed => {
                let svc_clone = svc.clone();
                let port_owned = port_name.to_string();
                let sample = data.chars().take(40).collect::<String>();
                thread::spawn(move || {
                    svc_clone.mark_port_as_scale(&port_owned, &sample, true);
                    let next_cfg = svc_clone.get_settings();
                    svc_clone.connect(next_cfg);
                });
                true
            }
            FlushDecision::ScaleSuppressed { count } => {
                let sample = data.chars().take(40).collect::<String>();
                logger::warn(format!(
                    "Bỏ qua dữ liệu nghi là cân trên {port_name} ({count}/{SCALE_STREAK_THRESHOLD}): '{sample}'"
                ));
                false
            }
            FlushDecision::Duplicate { dedup_secs } => {
                logger::info(format!(
                    "Bỏ qua dữ liệu quét trùng lặp trong {dedup_secs}s"
                ));
                false
            }
            FlushDecision::Deliver {
                auto_paste,
                paste_opts,
            } => {
                logger::info(format!("Scanned: {data}"));

                if auto_paste {
                    keyboard::handle_scanned_text(&data, paste_opts);
                } else {
                    logger::info(
                        "Đang tạm dừng tự động dán — chỉ lưu vào lịch sử quét gần nhất.",
                    );
                }

                svc.emit_event("scan-received", data);
                false
            }
        }
    }

    fn check_connection_health_with_ports(&self, available_ports: &[PortInfo]) {
        let (
            active_port,
            is_connected,
            cfg,
            siblings,
            manual_disconnect,
            reconnect_pending,
            last_attempt,
        ) = {
            let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            (
                guard
                    .active
                    .as_ref()
                    .map(|a| a.port_name.clone())
                    .unwrap_or_else(|| guard.cfg.port.clone()),
                guard.active.is_some(),
                guard.cfg.clone(),
                guard.sibling_ports.clone(),
                guard.manual_disconnect,
                guard.reconnect_pending,
                guard.last_reconnect_attempt,
            )
        };

        if is_connected && !active_port.is_empty() {
            let still_exists = available_ports
                .iter()
                .any(|p| p.path.eq_ignore_ascii_case(&active_port));
            if !still_exists {
                logger::warn(format!(
                    "Cổng kết nối {active_port} đã bị rút khỏi máy. Ngắt kết nối để chuẩn bị tìm lại."
                ));
                self.close_port_internal();
                {
                    let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                    guard.reconnect_pending = guard.cfg.auto_reconnect;
                    guard.last_reconnect_attempt = Some(Instant::now());
                }
                self.raise_status(false, "Đã ngắt kết nối");
                return;
            }
        }

        if !is_connected && !manual_disconnect && config_has_device(&cfg) && (reconnect_pending || !cfg.port.is_empty()) {
            let interval = Duration::from_secs(cfg.reconnect_interval_seconds.max(5));
            let due = last_attempt
                .map(|t| t.elapsed() >= interval)
                .unwrap_or(true);
            if !due {
                return;
            }

            let found = resolve_target_port(available_ports, &cfg, &siblings);

            if let Some(port) = found {
                let mut next_cfg = cfg;
                if !port.path.eq_ignore_ascii_case(&next_cfg.port) {
                    next_cfg.port = port.path.clone();
                    settings::save(&next_cfg);
                    self.emit_settings(&next_cfg);
                }
                self.connect(next_cfg);
            } else if due {
                let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                guard.last_reconnect_attempt = Some(Instant::now());
            }
        }
    }

    fn emit_event<S: serde::Serialize + Clone>(&self, event: &str, payload: S) {
        if let Ok(guard) = self.app.lock()
            && let Some(app) = guard.as_ref()
        {
            let _ = app.emit(event, payload);
        }
    }

    fn raise_status(&self, connected: bool, message: impl Into<String>) {
        let status = ConnectionStatus {
            connected,
            message: message.into(),
        };
        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.status = status.clone();
        }
        self.emit_event("status-changed", &status);
        if let Ok(guard) = self.status_cb.lock()
            && let Some(cb) = guard.as_ref()
        {
            cb(status);
        }
    }

    fn emit_ports(&self, ports: &[PortInfo]) {
        self.emit_event("ports-updated", ports);
    }

    fn emit_settings(&self, cfg: &AppSettings) {
        self.emit_event("settings-updated", cfg);
    }
}

fn com_sort_key(path: &str) -> (u8, u32, String) {
    let upper = path.to_ascii_uppercase();
    if let Some(rest) = upper.strip_prefix("COM")
        && let Ok(num) = rest.parse::<u32>()
    {
        return (0, num, upper);
    }
    (1, u32::MAX, upper)
}

fn collect_sibling_ports(ports: &[PortInfo], chosen_port: &str, cfg: &AppSettings) -> Vec<String> {
    ports
        .iter()
        .filter(|p| !p.path.eq_ignore_ascii_case(chosen_port))
        .filter(|p| {
            let same_vid_pid = !cfg.vendor_id.is_empty()
                && !cfg.product_id.is_empty()
                && p.vendor_id.eq_ignore_ascii_case(&cfg.vendor_id)
                && p.product_id.eq_ignore_ascii_case(&cfg.product_id);
            let same_name = !cfg.device_name.is_empty()
                && p.friendly_name
                    .to_lowercase()
                    .contains(&cfg.device_name.to_lowercase());
            same_vid_pid || same_name
        })
        .map(|p| p.path.clone())
        .collect()
}

/// Resolves which COM port to connect to.
/// Priority:
/// 1. Exact `cfg.port` match (unless its USB serial number explicitly conflicts with `cfg.serial_number`).
/// 2. Exact `cfg.serial_number` match (identifies the exact physical USB device across port swaps).
/// 3. Unambiguous `VID/PID` match (only when `serial_number` is empty, skipping known sibling devices).
/// 4. Unambiguous `DeviceName` match (only when `serial_number` is empty, skipping known sibling devices).
enum ProbeOutcome {
    CleanSilent,
    ScaleDetected(String),
    BusyOrError,
}

fn config_has_device(cfg: &AppSettings) -> bool {
    !cfg.port.is_empty()
        || !cfg.serial_number.is_empty()
        || (!cfg.vendor_id.is_empty() && !cfg.product_id.is_empty())
        || !cfg.device_name.is_empty()
}

/// Briefly opens a candidate port (~450ms) to check whether an electronic scale
/// is actively streaming weight frames or unsolicited data on it.
fn probe_port_is_scale(port_path: &str, cfg: &AppSettings) -> ProbeOutcome {
    let mut probe_cfg = cfg.clone();
    probe_cfg.port = port_path.to_string();

    let mut port = match open_configured_port(port_path, &probe_cfg) {
        Ok(p) => p,
        Err(_) => return ProbeOutcome::BusyOrError,
    };
    let _ = port.set_timeout(Duration::from_millis(120));

    let start = Instant::now();
    let mut buf = [0u8; 512];
    let mut accumulated = String::new();

    while start.elapsed() < Duration::from_millis(450) {
        match port.read(&mut buf) {
            Ok(n) if n > 0 => {
                let s = decode_bytes(&buf[..n], &cfg.encoding);
                accumulated.push_str(&s);

                let mut non_empty_lines = 0usize;
                for line in accumulated.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    non_empty_lines += 1;
                    if looks_like_scale_data(trimmed) {
                        return ProbeOutcome::ScaleDetected(trimmed.to_string());
                    }
                }
                if non_empty_lines >= 3 && !accumulated.contains('|') {
                    let sample = accumulated.trim().chars().take(40).collect::<String>();
                    return ProbeOutcome::ScaleDetected(sample);
                }
            }
            _ => {}
        }
    }

    let trimmed = accumulated.trim();
    if !trimmed.is_empty() && looks_like_scale_data(trimmed) {
        return ProbeOutcome::ScaleDetected(trimmed.to_string());
    }

    ProbeOutcome::CleanSilent
}

/// Parses a scale-style numeric reading: optional single leading sign (`+`, `-`, `=`),
/// optional spaces after the sign, digits, and at most one decimal separator (`.` or `,`).
/// Returns `(has_sign_or_eq, has_decimal)` if valid, or `None` otherwise.
fn parse_scale_number(s: &str) -> Option<(bool, bool)> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (has_sign, rest) = if let Some(r) = trimmed.strip_prefix(['+', '-', '=']) {
        (true, r.trim_start())
    } else {
        (false, trimmed)
    };
    if rest.is_empty() || rest.starts_with(['.', ',']) || rest.ends_with(['.', ',']) {
        return None;
    }

    let mut sep_count = 0usize;
    let mut digit_count = 0usize;
    for ch in rest.chars() {
        if ch.is_ascii_digit() {
            digit_count += 1;
        } else if ch == '.' || ch == ',' {
            sep_count += 1;
            if sep_count > 1 {
                return None;
            }
        } else {
            return None;
        }
    }

    if digit_count == 0 {
        return None;
    }
    Some((has_sign, sep_count == 1))
}

/// Returns true if the payload strongly matches an electronic scale output
/// (e.g. `ST,GS,+ 0.000kg`, `=0012.50`, `0.00 kg`, `-0.05 g`, `OL`),
/// while never misclassifying CCCD QR strings (`|`), dates, phone numbers,
/// or pure integer UIDs/barcodes.
pub fn looks_like_scale_data(data: &str) -> bool {
    let trimmed = data.trim();
    if trimmed.is_empty() || trimmed.len() > 48 || trimmed.contains('|') {
        return false;
    }

    let upper = trimmed.to_ascii_uppercase();

    // Exact short overload / status tokens emitted by scales.
    if matches!(
        upper.as_str(),
        "OL" | "OVER" | "ST,OL" | "US,OL" | "OL,GS" | "OL,NT"
    ) {
        return true;
    }

    // Standard scale protocol headers (CAS, Ohaus, Mettler, Jadever, Yaohua, etc.).
    let scale_prefixes = [
        "ST,GS", "ST,NT", "US,GS", "US,NT", "OL,GS", "OL,NT", "GS,", "NT,", "WN ", "GW ", "NW ",
        "WT ", "S S ", "S D ",
    ];
    if scale_prefixes.iter().any(|p| upper.starts_with(p)) {
        return true;
    }

    // Weight with trailing unit (e.g. "+  0.000kg", "12.50 kg", "-0.5 g", "0.00lb").
    // Require whitespace, a sign/equals, or a decimal separator so plain alphanumeric
    // product/lot codes like "00GR", "12KG", "123456G" are never flagged as scale readings.
    if upper.len() <= 32 {
        let units = ["KG", "GR", "LBS", "LB", "OZ", "MG", "CT", "G"];
        for unit in units {
            if let Some(prefix) = upper.strip_suffix(unit) {
                let has_space_before_unit = prefix.ends_with(' ') || prefix.ends_with('\t');
                if let Some((has_sign, has_decimal)) = parse_scale_number(prefix)
                    && (has_space_before_unit || has_sign || has_decimal)
                {
                    return true;
                }
            }
        }
    }

    // Pure signed/decimal scale reading without unit (e.g. "=0000.00", "+001.250", "-  0.05", "0.000").
    // Requires a single decimal separator so dates ("12.02.2026"), phone numbers ("+84912345678"),
    // and dashed/integer barcodes ("-12345", "001099012345") are not matched.
    if upper.len() <= 16
        && let Some((_, has_decimal)) = parse_scale_number(&upper)
        && has_decimal
    {
        return true;
    }

    false
}

fn resolve_target_port(
    ports: &[PortInfo],
    cfg: &AppSettings,
    sibling_ports: &[String],
) -> Option<PortInfo> {
    if !cfg.port.is_empty()
        && let Some(exact) = ports
            .iter()
            .find(|p| !p.is_scale && p.path.eq_ignore_ascii_case(&cfg.port))
    {
        let serial_conflicts = !cfg.serial_number.is_empty()
            && !exact.serial_number.is_empty()
            && !exact.serial_number.eq_ignore_ascii_case(&cfg.serial_number);
        if !serial_conflicts {
            return Some(exact.clone());
        }
    }

    if !cfg.serial_number.is_empty() {
        return ports
            .iter()
            .find(|p| !p.is_scale && p.serial_number.eq_ignore_ascii_case(&cfg.serial_number))
            .cloned();
    }

    let is_sibling = |p: &PortInfo| {
        sibling_ports
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&p.path))
    };

    if !cfg.vendor_id.is_empty() && !cfg.product_id.is_empty() {
        let mut matches: Vec<&PortInfo> = ports
            .iter()
            .filter(|p| {
                !p.is_scale
                    && !is_sibling(p)
                    && p.vendor_id.eq_ignore_ascii_case(&cfg.vendor_id)
                    && p.product_id.eq_ignore_ascii_case(&cfg.product_id)
            })
            .collect();
        if matches.len() == 1 {
            return matches.pop().cloned();
        }
    }

    if !cfg.device_name.is_empty() {
        let needle = cfg.device_name.to_lowercase();
        let mut matches: Vec<&PortInfo> = ports
            .iter()
            .filter(|p| {
                !p.is_scale && !is_sibling(p) && p.friendly_name.to_lowercase().contains(&needle)
            })
            .collect();
        if matches.len() == 1 {
            return matches.pop().cloned();
        }
    }

    None
}

fn strip_com_suffix(port_path: &str, raw_name: &str) -> String {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let suffix = format!("({port_path})");
    if let Some(idx) = trimmed.to_lowercase().rfind(&suffix.to_lowercase()) {
        return trimmed[..idx].trim_end().to_string();
    }
    if let Some(idx) = trimmed.to_lowercase().rfind("(com")
        && trimmed[idx..].ends_with(')')
    {
        return trimmed[..idx].trim_end().to_string();
    }
    trimmed.to_string()
}

fn drain_complete_lines(pending_bytes: &mut Vec<u8>, encoding: &str) -> Option<Vec<String>> {
    let last_term = pending_bytes
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')?;

    let complete = pending_bytes[..=last_term].to_vec();
    pending_bytes.drain(..=last_term);

    let decoded = decode_bytes(&complete, encoding);
    let lines = decoded
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Some(lines)
}

fn decode_bytes(bytes: &[u8], encoding: &str) -> String {
    if encoding.eq_ignore_ascii_case("ascii") {
        bytes
            .iter()
            .map(|&b| if b <= 0x7F { b as char } else { '?' })
            .collect()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn open_configured_port(
    target_port: &str,
    config: &AppSettings,
) -> Result<Box<dyn serialport::SerialPort>, String> {
    let builder = serialport::new(target_port, config.baud_rate)
        .data_bits(parse_data_bits(config.data_bits))
        .parity(parse_parity(&config.parity))
        .stop_bits(parse_stop_bits(config.stop_bits))
        .timeout(Duration::from_millis(40));

    #[cfg(windows)]
    {
        let mut port = builder.open_native().map_err(|e| e.to_string())?;
        apply_windows_config(&port, &config.parity, config.stop_bits)?;
        // Assert DTR & RTS so USB CDC 2D scanners do not stall after the first 64-byte packet.
        let _ = serialport::SerialPort::write_data_terminal_ready(&mut port, true);
        let _ = serialport::SerialPort::write_request_to_send(&mut port, true);
        Ok(Box::new(port))
    }

    #[cfg(not(windows))]
    {
        let mut port = builder.open().map_err(|e| e.to_string())?;
        let _ = port.write_data_terminal_ready(true);
        let _ = port.write_request_to_send(true);
        Ok(port)
    }
}

#[cfg(windows)]
fn apply_windows_config(
    port: &serialport::COMPort,
    parity: &str,
    stop_bits: f32,
) -> Result<(), String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Devices::Communication::{
        DCB, GetCommState, MARKPARITY, ONE5STOPBITS, SPACEPARITY, SetCommState, SetupComm,
    };

    let handle = port.as_raw_handle();
    unsafe {
        // Reserve a generous 16KB RX buffer for long 2D QR bursts.
        let _ = SetupComm(handle, 16384, 4096);
    }

    let lower_parity = parity.to_lowercase();
    let needs_mark_or_space = matches!(lower_parity.as_str(), "mark" | "space");
    let needs_one_point_five = (1.25..=1.75).contains(&stop_bits);

    if !needs_mark_or_space && !needs_one_point_five {
        return Ok(());
    }

    unsafe {
        let mut dcb: DCB = std::mem::zeroed();
        dcb.DCBlength = std::mem::size_of::<DCB>() as u32;
        if GetCommState(handle, &mut dcb) == 0 {
            return Err("GetCommState failed".to_string());
        }
        if lower_parity == "mark" {
            dcb.Parity = MARKPARITY;
        } else if lower_parity == "space" {
            dcb.Parity = SPACEPARITY;
        }
        if needs_one_point_five {
            dcb.StopBits = ONE5STOPBITS;
        }
        if SetCommState(handle, &dcb) == 0 {
            return Err("SetCommState failed".to_string());
        }
    }
    Ok(())
}

fn parse_data_bits(bits: u8) -> DataBits {
    match bits {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        _ => DataBits::Eight,
    }
}

fn parse_parity(parity: &str) -> Parity {
    match parity.to_lowercase().as_str() {
        "even" => Parity::Even,
        "odd" => Parity::Odd,
        // `mark` and `space` are applied via Win32 DCB after open.
        _ => Parity::None,
    }
}

fn parse_stop_bits(stop_bits: f32) -> StopBits {
    if stop_bits >= 2.0 {
        StopBits::Two
    } else {
        // `1.5` is applied via Win32 DCB after open.
        StopBits::One
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_com_suffix_removes_trailing_port() {
        assert_eq!(
            strip_com_suffix("COM3", "USB-SERIAL CH340 (COM3)"),
            "USB-SERIAL CH340"
        );
        assert_eq!(strip_com_suffix("COM12", "Prolific USB (COM12)"), "Prolific USB");
        assert_eq!(strip_com_suffix("COM3", "Simple Reader"), "Simple Reader");
    }

    #[test]
    fn resolve_target_port_returns_none_when_unconfigured() {
        let ports = vec![
            PortInfo::new("COM1".into(), "Communications Port".into(), "".into(), "".into(), "".into()),
            PortInfo::new("COM5".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
        ];
        let cfg = AppSettings::default();
        assert!(!config_has_device(&cfg));
        assert!(resolve_target_port(&ports, &cfg, &[]).is_none());
    }

    #[test]
    fn resolve_target_port_prefers_selected_com_when_two_devices_share_name() {
        let ports = vec![
            PortInfo::new("COM3".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
            PortInfo::new("COM5".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
        ];
        let cfg = AppSettings {
            port: "COM5".into(),
            vendor_id: "1A86".into(),
            product_id: "7523".into(),
            device_name: "USB-SERIAL CH340".into(),
            ..AppSettings::default()
        };

        let resolved = resolve_target_port(&ports, &cfg, &[]).unwrap();
        assert_eq!(resolved.path, "COM5");
    }

    #[test]
    fn resolve_target_port_uses_serial_number_when_ports_swap_or_move() {
        let ports = vec![
            PortInfo::new("COM3".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "SN_A".into()),
            PortInfo::new("COM7".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "SN_B".into()),
        ];
        let cfg = AppSettings {
            port: "COM5".into(),
            vendor_id: "1A86".into(),
            product_id: "7523".into(),
            device_name: "USB-SERIAL CH340".into(),
            serial_number: "SN_B".into(),
            ..AppSettings::default()
        };

        let resolved = resolve_target_port(&ports, &cfg, &[]).unwrap();
        assert_eq!(resolved.path, "COM7");
    }

    #[test]
    fn resolve_target_port_does_not_hijack_sibling_device_without_serial_number() {
        let ports_initial = vec![
            PortInfo::new("COM3".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
            PortInfo::new("COM5".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
        ];
        let cfg = AppSettings {
            port: "COM5".into(),
            vendor_id: "1A86".into(),
            product_id: "7523".into(),
            device_name: "USB-SERIAL CH340".into(),
            ..AppSettings::default()
        };
        let siblings = collect_sibling_ports(&ports_initial, "COM5", &cfg);
        assert_eq!(siblings, vec!["COM3"]);

        // COM5 is unplugged while sibling COM3 remains connected.
        let ports_after_unplug = vec![
            PortInfo::new("COM3".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
        ];
        assert!(resolve_target_port(&ports_after_unplug, &cfg, &siblings).is_none());
    }

    #[test]
    fn resolve_target_port_reconnects_single_device_when_com_changes() {
        let ports = vec![
            PortInfo::new("COM4".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into()),
        ];
        let cfg = AppSettings {
            port: "COM3".into(),
            vendor_id: "1A86".into(),
            product_id: "7523".into(),
            device_name: "USB-SERIAL CH340".into(),
            ..AppSettings::default()
        };
        let resolved = resolve_target_port(&ports, &cfg, &[]).unwrap();
        assert_eq!(resolved.path, "COM4");
    }

    #[test]
    fn decode_bytes_handles_utf8_and_ascii() {
        assert_eq!(decode_bytes("Nguyễn".as_bytes(), "utf8"), "Nguyễn");
        assert_eq!(decode_bytes(b"ABC\xFF", "ascii"), "ABC?");
    }

    #[test]
    fn drain_complete_lines_preserves_split_utf8_and_trailing_bytes() {
        let full = "037205004649||Nguyễn Thanh Hùng|13022005\r\n001".as_bytes();
        // Split right inside multi-byte UTF-8 sequence for "ễ"
        let mut pending = full[..20].to_vec();
        assert!(drain_complete_lines(&mut pending, "utf8").is_none());

        pending.extend_from_slice(&full[20..]);
        let lines = drain_complete_lines(&mut pending, "utf8").unwrap();
        assert_eq!(lines, vec!["037205004649||Nguyễn Thanh Hùng|13022005"]);
        assert_eq!(pending, b"001");
    }

    #[test]
    fn looks_like_scale_data_detects_scales_and_allows_card_readers() {
        // Scale payloads
        assert!(looks_like_scale_data("ST,GS,+  0.000kg"));
        assert!(looks_like_scale_data("US,NT,-0012.5g"));
        assert!(looks_like_scale_data("WN   12.34 kg"));
        assert!(looks_like_scale_data("=0000.00"));
        assert!(looks_like_scale_data("0.00 kg"));
        assert!(looks_like_scale_data("1250 g"));
        assert!(looks_like_scale_data("OL"));
        assert!(looks_like_scale_data("-  0.05"));

        // CCCD QR / Chip / RFID / Barcode payloads must NOT be flagged as scale
        assert!(!looks_like_scale_data(
            "001099012345|012345678|NGUYEN VAN A|01011999|Nam|Ha Noi|01012022"
        ));
        assert!(!looks_like_scale_data("001099012345"));
        assert!(!looks_like_scale_data("8938505974192"));
        assert!(!looks_like_scale_data("04A1B2C3D4"));
        assert!(!looks_like_scale_data("12.02.2026"));
        assert!(!looks_like_scale_data("192.168.1.1"));
        assert!(!looks_like_scale_data("+84912345678"));
        assert!(!looks_like_scale_data("-12345"));
        assert!(!looks_like_scale_data("=12345"));
        assert!(!looks_like_scale_data("123456G"));
        assert!(!looks_like_scale_data("00GR"));
        assert!(!looks_like_scale_data("00KG"));
        assert!(!looks_like_scale_data("12MG"));
        assert!(!looks_like_scale_data("99CT"));
        assert!(!looks_like_scale_data("05LB"));
        assert!(!looks_like_scale_data("08OZ"));
    }

    #[test]
    fn scale_streak_requires_sustained_stream_before_blacklisting() {
        let mut streak = ScaleStreak::default();
        let t0 = Instant::now();

        // Single scan or burst within <150ms must NOT blacklist the port.
        assert_eq!(streak.record_at("COM3", t0), (1, false));
        assert_eq!(streak.record_at("COM3", t0 + Duration::from_millis(5)), (2, false));
        assert_eq!(streak.record_at("COM3", t0 + Duration::from_millis(10)), (3, false));

        // Sustained streaming >=150ms confirms it is a scale.
        assert_eq!(streak.record_at("COM3", t0 + Duration::from_millis(200)), (4, true));

        // Normal scan resets the streak.
        streak.reset();
        assert_eq!(streak.record_at("COM3", t0 + Duration::from_millis(300)), (1, false));

        // Scans spaced beyond SCALE_STREAK_WINDOW do not accumulate.
        assert_eq!(streak.record_at("COM3", t0 + Duration::from_secs(6)), (1, false));
    }

    #[test]
    fn resolve_target_port_skips_excluded_scale_ports() {
        let mut scale_port =
            PortInfo::new("COM3".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into());
        scale_port.is_scale = true;
        let reader_port =
            PortInfo::new("COM5".into(), "USB-SERIAL CH340".into(), "1A86".into(), "7523".into(), "".into());
        let ports = vec![scale_port.clone(), reader_port];

        let cfg = AppSettings {
            port: "COM3".into(),
            vendor_id: "1A86".into(),
            product_id: "7523".into(),
            device_name: "USB-SERIAL CH340".into(),
            ..AppSettings::default()
        };
        // Skips scale port COM3 and resolves non-scale port COM5.
        assert_eq!(resolve_target_port(&ports, &cfg, &[]).unwrap().path, "COM5");

        // When only the scale port exists, resolve_target_port refuses to connect to it.
        let only_scale = vec![scale_port];
        assert!(resolve_target_port(&only_scale, &cfg, &[]).is_none());
    }
}
