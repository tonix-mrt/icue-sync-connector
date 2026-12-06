use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 256 * 1024;

struct LoggerState {
    file: Option<File>,
    echo_console: bool,
}

static LOGGER: OnceLock<Mutex<LoggerState>> = OnceLock::new();

pub fn default_log_path() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("iCue Sync Connector")
            .join("connector.log");
    }
    PathBuf::from("connector.log")
}

/// Initializes file logging (truncating if > 256 KB) and optional console echoing.
pub fn init(log_path: Option<&Path>, echo_console: bool) {
    let path = log_path.map(Path::to_path_buf).unwrap_or_else(default_log_path);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = fs::write(&path, b"");
        }
    }
    let file = OpenOptions::new().create(true).append(true).open(&path).ok();
    let _ = LOGGER.set(Mutex::new(LoggerState { file, echo_console }));
}

#[repr(C)]
struct SystemTimeWin {
    w_year: u16,
    w_month: u16,
    w_day_of_week: u16,
    w_day: u16,
    w_hour: u16,
    w_minute: u16,
    w_second: u16,
    w_milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
}

fn timestamp_now() -> String {
    let mut st = SystemTimeWin {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    if st.w_year > 0 {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.w_year, st.w_month, st.w_day, st.w_hour, st.w_minute, st.w_second
        )
    } else {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("unix:{secs}")
    }
}

pub fn log_info(msg: &str) {
    write_line("INFO", msg, false);
}

pub fn log_error(msg: &str) {
    write_line("ERROR", msg, true);
}

fn write_line(level: &str, msg: &str, is_err: bool) {
    let line = format!("[{}][{}] {}", timestamp_now(), level, msg);
    if let Some(mu) = LOGGER.get() {
        if let Ok(mut guard) = mu.lock() {
            if let Some(f) = guard.file.as_mut() {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
            if guard.echo_console {
                if is_err {
                    eprintln!("{line}");
                } else {
                    println!("{line}");
                }
            }
            return;
        }
    }
    if is_err {
        eprintln!("{line}");
    } else {
        println!("{line}");
    }
}
