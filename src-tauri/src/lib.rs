mod admin;
mod autostart;
mod hotplug;
mod keyboard;
mod logger;
mod models;
mod serial_service;
mod settings;
mod single_instance;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, WindowEvent};

use models::{AppInitState, AppSettings, ApplySettingsPayload, PortInfo};
use serial_service::SerialPortService;

struct AppState {
    serial: SerialPortService,
    is_admin: bool,
    paste_toggle_item: Arc<Mutex<Option<MenuItem<tauri::Wry>>>>,
}

fn tray_paste_label(auto_paste: bool) -> &'static str {
    if auto_paste {
        "Tạm dừng tự động dán"
    } else {
        "Tiếp tục tự động dán"
    }
}

fn sync_tray_paste_label(state: &AppState, auto_paste: bool) {
    if let Ok(guard) = state.paste_toggle_item.lock()
        && let Some(item) = guard.as_ref()
    {
        let _ = item.set_text(tray_paste_label(auto_paste));
    }
}

fn show_main_window(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(win) = handle.get_webview_window("main") {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
            let _ = win.set_always_on_top(true);
            let _ = win.set_always_on_top(false);
        }
    });
}

#[tauri::command]
fn get_init_state(state: State<AppState>) -> AppInitState {
    AppInitState {
        settings: state.serial.get_settings(),
        ports: state.serial.list_ports_annotated(),
        status: state.serial.get_status(),
        is_admin: state.is_admin,
        last_scan: state.serial.get_last_scan(),
    }
}

#[tauri::command]
fn refresh_ports(state: State<AppState>) -> Vec<PortInfo> {
    state.serial.list_ports_annotated()
}

#[tauri::command]
async fn probe_scale_ports(state: State<'_, AppState>) -> Result<Vec<PortInfo>, String> {
    let serial = state.serial.clone();
    tauri::async_runtime::spawn_blocking(move || serial.probe_and_filter_ports())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_port_excluded(state: State<AppState>, port: String, excluded: bool) -> AppSettings {
    state.serial.set_port_excluded(&port, excluded)
}

#[tauri::command]
fn apply_settings(state: State<AppState>, payload: ApplySettingsPayload) -> AppSettings {
    let mut vid = String::new();
    let mut pid = String::new();
    let mut dev = String::new();
    let mut serial_number = String::new();

    if !payload.port.is_empty() {
        let ports = SerialPortService::list_ports();
        if let Some(found) = ports
            .into_iter()
            .find(|p| p.path.eq_ignore_ascii_case(&payload.port))
        {
            vid = found.vendor_id;
            pid = found.product_id;
            dev = found.friendly_name;
            serial_number = found.serial_number;
        }
    }

    let prev = state.serial.get_settings();
    let next = AppSettings {
        port: payload.port,
        vendor_id: vid,
        product_id: pid,
        device_name: dev,
        serial_number,
        baud_rate: payload.baud_rate,
        data_bits: payload.data_bits,
        parity: payload.parity,
        stop_bits: payload.stop_bits,
        encoding: payload.encoding,
        start_with_windows: payload.start_with_windows,
        auto_reconnect: prev.auto_reconnect,
        reconnect_interval_seconds: prev.reconnect_interval_seconds,
        auto_paste: payload.auto_paste.unwrap_or(prev.auto_paste),
        post_scan_key: payload.post_scan_key.unwrap_or(prev.post_scan_key),
        paste_delay_ms: payload.paste_delay_ms.unwrap_or(prev.paste_delay_ms),
        enter_delay_ms: payload.enter_delay_ms.unwrap_or(prev.enter_delay_ms),
        restore_clipboard: payload.restore_clipboard.unwrap_or(prev.restore_clipboard),
        deduplicate_seconds: payload.deduplicate_seconds.unwrap_or(prev.deduplicate_seconds),
        filter_scale_ports: payload.filter_scale_ports.unwrap_or(prev.filter_scale_ports),
        excluded_ports: prev.excluded_ports,
    };

    settings::save(&next);
    autostart::set_auto_start(next.start_with_windows);
    sync_tray_paste_label(&state, next.auto_paste);

    // Only reconnect COM port if serial connection parameters changed or not currently connected.
    let serial_params_changed = prev.port != next.port
        || prev.baud_rate != next.baud_rate
        || prev.data_bits != next.data_bits
        || prev.parity != next.parity
        || (prev.stop_bits - next.stop_bits).abs() > f32::EPSILON
        || prev.encoding != next.encoding;

    if serial_params_changed || !state.serial.is_connected() {
        let serial = state.serial.clone();
        let cfg = next.clone();
        std::thread::spawn(move || serial.connect(cfg));
    } else {
        state.serial.update_scan_settings(next.clone());
    }

    next
}

#[tauri::command]
fn set_auto_paste(state: State<AppState>, enabled: bool) -> AppSettings {
    let updated = state.serial.set_auto_paste(enabled);
    sync_tray_paste_label(&state, updated.auto_paste);
    updated
}

#[tauri::command]
fn disconnect_port(state: State<AppState>) {
    state.serial.disconnect();
}

#[tauri::command]
fn reconnect_port(state: State<AppState>) {
    let serial = state.serial.clone();
    std::thread::spawn(move || serial.reconnect());
}

#[tauri::command]
fn copy_last_scan(state: State<AppState>) -> Result<bool, String> {
    if let Some(text) = state.serial.get_last_scan() {
        keyboard::set_clipboard_text(&text)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let no_mutex = args.iter().any(|a| a == "--no-mutex");
    let no_admin = args.iter().any(|a| a == "--no-admin");
    let start_hidden = args.iter().any(|a| a == "--hidden");
    let is_relaunch = args.iter().any(|a| a == "--relaunch");

    logger::info("=== SmartID Reader start ===");

    // Single instance guard (Named Mutex + Named Pipe signal).
    let mut _instance_guard = if !no_mutex {
        match single_instance::acquire_or_signal(is_relaunch) {
            Some(guard) => Some(guard),
            None => return,
        }
    } else {
        None
    };

    // Administrator privilege check & UAC relaunch.
    let is_admin = admin::is_running_as_admin();
    logger::info(format!("Admin: {is_admin}"));

    if !is_admin && !no_admin && !is_relaunch {
        if start_hidden {
            logger::warn("Khởi động nền không có quyền Admin (chạy ở chế độ người dùng thường).");
        } else {
            let _relaunch_guard = single_instance::acquire_relaunch_guard();
            let mut child_args: Vec<String> =
                args.iter().filter(|a| *a != "--relaunch").cloned().collect();
            child_args.push("--relaunch".to_string());
            if admin::try_relaunch_as_admin(&child_args) {
                drop(_instance_guard.take());
                logger::info("Relaunching as admin, bye.");
                return;
            }
            drop(_relaunch_guard);
            logger::warn("UAC declined, running without admin.");
            admin::show_message_box(
                "Cảnh báo quyền hạn",
                "Ứng dụng cần quyền Administrator để hoạt động chính xác (ghi cấu hình, log và giả lập bàn phím).\n\nVui lòng khởi động lại phần mềm bằng cách chuột phải chọn 'Run as administrator'.",
                false,
            );
        }
    }

    // Start Named Pipe server immediately so any duplicate launch during boot restores this instance.
    let pipe_server = single_instance::start_pipe_server();

    let initial_settings = settings::load();
    autostart::set_auto_start(initial_settings.start_with_windows);

    let serial = SerialPortService::new(initial_settings.clone());
    let exiting = Arc::new(AtomicBool::new(false));
    let paste_toggle_item = Arc::new(Mutex::new(None));

    let serial_for_setup = serial.clone();
    let serial_for_exit = serial.clone();
    let exiting_for_setup = exiting.clone();
    let exiting_for_window = exiting.clone();
    let paste_toggle_for_setup = paste_toggle_item.clone();
    let initial_for_setup = initial_settings;

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            serial,
            is_admin,
            paste_toggle_item,
        })
        .invoke_handler(tauri::generate_handler![
            get_init_state,
            refresh_ports,
            probe_scale_ports,
            set_port_excluded,
            apply_settings,
            set_auto_paste,
            disconnect_port,
            reconnect_port,
            copy_last_scan,
        ])
        .setup(move |app| {
            let app_handle = app.handle().clone();

            // Build System Tray
            let show_item =
                MenuItem::with_id(app, "show", "Mở bảng điều khiển", true, None::<&str>)?;
            let paste_item = MenuItem::with_id(
                app,
                "toggle-paste",
                tray_paste_label(initial_for_setup.auto_paste),
                true,
                None::<&str>,
            )?;
            let reconnect_item =
                MenuItem::with_id(app, "reconnect", "Kết nối lại cổng COM", true, None::<&str>)?;
            let admin_label = if is_admin {
                "Đang chạy quyền Admin ✓"
            } else {
                "Chạy quyền Admin"
            };
            let admin_item = MenuItem::with_id(app, "admin", admin_label, false, None::<&str>)?;
            let sep1 = PredefinedMenuItem::separator(app)?;
            let sep2 = PredefinedMenuItem::separator(app)?;
            let exit_item = MenuItem::with_id(app, "exit", "Thoát", true, None::<&str>)?;

            if let Ok(mut guard) = paste_toggle_for_setup.lock() {
                *guard = Some(paste_item.clone());
            }

            let menu = Menu::with_items(
                app,
                &[
                    &show_item,
                    &paste_item,
                    &reconnect_item,
                    &sep1,
                    &admin_item,
                    &sep2,
                    &exit_item,
                ],
            )?;

            let base_tooltip = if is_admin {
                "SmartID Reader (Admin)"
            } else {
                "SmartID Reader"
            };

            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip(base_tooltip)
                .show_menu_on_left_click(false)
                .on_menu_event({
                    let serial = serial_for_exit.clone();
                    let exiting = exiting_for_setup.clone();
                    let paste_item = paste_item.clone();
                    move |app, event| match event.id.as_ref() {
                        "show" => show_main_window(app),
                        "toggle-paste" => {
                            let current = serial.get_settings().auto_paste;
                            let updated = serial.set_auto_paste(!current);
                            let _ = paste_item.set_text(tray_paste_label(updated.auto_paste));
                        }
                        "reconnect" => serial.reconnect(),
                        "exit" => {
                            exiting.store(true, Ordering::SeqCst);
                            serial.dispose();
                            logger::info("=== SmartID Reader exit ===");
                            app.exit(0);
                        }
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| match event {
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    }
                    | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => {
                        show_main_window(tray.app_handle());
                    }
                    _ => {}
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let tray = tray_builder.build(app)?;

            // Attach serial status updates to tray tooltip
            let tray_handle = tray.clone();
            serial_for_setup.attach_app(app_handle.clone(), move |status| {
                let prefix = if is_admin {
                    "SmartID Reader (Admin)"
                } else {
                    "SmartID Reader"
                };
                let mark = if status.connected { "✔" } else { "✖" };
                let tip = format!("{prefix}\n{mark} {}", status.message);
                let truncated: String = tip.chars().take(63).collect();
                let _ = tray_handle.set_tooltip(Some(truncated));
            });

            // Named pipe server to restore window when another instance launches
            let pipe_app = app_handle.clone();
            pipe_server.attach_restore(move || {
                show_main_window(&pipe_app);
            });

            // Hardware USB hot-plug listener (WM_DEVICECHANGE)
            let serial_hotplug = serial_for_setup.clone();
            hotplug::start_listener(move || {
                serial_hotplug.notify_hardware_change();
            });

            // Connect initial COM port in background so UI opens immediately & start 3s monitor
            let serial_init = serial_for_setup.clone();
            std::thread::spawn(move || serial_init.connect(initial_for_setup));
            serial_for_setup.start_monitor_loop();

            if start_hidden {
                logger::info("Khởi động ẩn xuống khay hệ thống.");
            } else {
                show_main_window(&app_handle);
            }

            Ok(())
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event
                && !exiting_for_window.load(Ordering::SeqCst)
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!());

    if let Err(err) = result {
        logger::error(format!("Startup FAILED: {err}"));
        admin::show_message_box(
            "SmartID Reader",
            &format!("Lỗi khởi động:\n{err}"),
            true,
        );
    }
}
