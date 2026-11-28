use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use chrono::Local;

const MAX_LOG_FILE_DAYS: usize = 7;

struct LogState {
    log_dir: PathBuf,
    pruned: bool,
}

static LOG_STATE: OnceLock<Mutex<LogState>> = OnceLock::new();

fn default_log_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("APPDATA"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("SmartIDReader")
        .join("logs")
}

fn state() -> &'static Mutex<LogState> {
    LOG_STATE.get_or_init(|| {
        Mutex::new(LogState {
            log_dir: default_log_dir(),
            pruned: false,
        })
    })
}

fn append_to_daily_file(log_dir: &PathBuf, pruned: &mut bool, line: &str) {
    if fs::create_dir_all(log_dir).is_err() {
        return;
    }

    if !*pruned {
        *pruned = true;
        prune_old_logs(log_dir);
    }

    let date_str = Local::now().format("%Y-%m-%d");
    let file_path = log_dir.join(format!("smartid-{date_str}.log"));
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(file_path) {
        let _ = writeln!(file, "{line}");
    }
}

fn prune_old_logs(log_dir: &PathBuf) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("smartid-") && n.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();

    files.sort();
    if files.len() > MAX_LOG_FILE_DAYS {
        let remove_count = files.len() - MAX_LOG_FILE_DAYS;
        for old_file in files.into_iter().take(remove_count) {
            let _ = fs::remove_file(old_file);
        }
    }
}

fn push_line(level: &str, message: &str) {
    let ts = Local::now().format("%H:%M:%S");
    let line = format!("[{ts} {level}] {message}");

    #[cfg(debug_assertions)]
    println!("{line}");

    let mut guard = match state().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let log_dir = guard.log_dir.clone();
    let mut pruned = guard.pruned;
    append_to_daily_file(&log_dir, &mut pruned, &line);
    guard.pruned = pruned;
}

pub fn info(msg: impl AsRef<str>) {
    push_line("INF", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    push_line("WRN", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    push_line("ERR", msg.as_ref());
}
