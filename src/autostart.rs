use crate::config::BridgeConfig;
use std::ffi::{c_char, c_void};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;

const HKEY_CURRENT_USER: isize = -0x7FFF_FFFF; // 0x80000001
const KEY_QUERY_VALUE: u32 = 0x0001;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_ALREADY_EXISTS: u32 = 183;
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
const PROCESS_POWER_THROTTLING: u32 = 4;
const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 0x1;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const APP_NAME: &str = "iCue Sync Connector";
pub const AUTOSTART_VALUE_NAME: &str = "iCueSyncConnector";
const LEGACY_AUTOSTART_VALUE_NAME: &str = "IcueTridentZBridge";
pub const TRAY_EXE_NAME: &str = "icue-sync-connector-tray.exe";
const LEGACY_TRAY_EXE_NAME: &str = "icue-tridentz-tray.exe";
pub const CLI_EXE_NAME: &str = "icue-sync-connector.exe";
pub const SDK_DLL_NAME: &str = "iCUESDK.x64_2019.dll";

type HKEY = *mut c_void;
type HANDLE = *mut c_void;

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        h_key: HKEY,
        lp_sub_key: *const u16,
        ul_options: u32,
        sam_desired: u32,
        phk_result: *mut HKEY,
    ) -> i32;
    fn RegSetValueExW(
        h_key: HKEY,
        lp_value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        lp_data: *const u8,
        cb_data: u32,
    ) -> i32;
    fn RegDeleteValueW(h_key: HKEY, lp_value_name: *const u16) -> i32;
    fn RegQueryValueExW(
        h_key: HKEY,
        lp_value_name: *const u16,
        lp_reserved: *mut u32,
        lp_type: *mut u32,
        lp_data: *mut u8,
        lpcb_data: *mut u32,
    ) -> i32;
    fn RegCloseKey(h_key: HKEY) -> i32;
}

#[repr(C)]
struct ProcessPowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *mut c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> HANDLE;
    fn CloseHandle(h_object: HANDLE) -> i32;
    fn GetLastError() -> u32;
    fn GetCurrentProcess() -> HANDLE;
    fn SetPriorityClass(h_process: HANDLE, dw_priority_class: u32) -> i32;
    fn GetModuleHandleA(lp_module_name: *const c_char) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const c_char) -> *const c_void;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct SingleInstanceGuard {
    handle: HANDLE,
}

impl SingleInstanceGuard {
    /// Tries to acquire the process-wide single-instance mutex. Returns `Ok(None)` if already running.
    pub fn try_acquire() -> Result<Option<Self>, String> {
        let name = to_wide(r"Local\iCueSyncConnector_SingleInstance");
        let handle = unsafe { CreateMutexW(ptr::null_mut(), 0, name.as_ptr()) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("CreateMutexW fehlgeschlagen (Win32 Error {err})"));
        }
        let last = unsafe { GetLastError() };
        if last == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(Self { handle }))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

/// Lowers process scheduling priority to `IDLE_PRIORITY_CLASS` and enables Windows 11 Efficiency
/// Mode (`EcoQoS`) so background sync never steals boost clocks or game frametimes.
pub fn set_below_normal_priority() {
    type SetProcessInfoFn = unsafe extern "system" fn(HANDLE, u32, *const c_void, u32) -> i32;

    unsafe {
        let proc_h = GetCurrentProcess();
        if SetPriorityClass(proc_h, IDLE_PRIORITY_CLASS) == 0 {
            SetPriorityClass(proc_h, BELOW_NORMAL_PRIORITY_CLASS);
        }
        let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr() as *const c_char);
        if !k32.is_null() {
            let sym = GetProcAddress(k32, b"SetProcessInformation\0".as_ptr() as *const c_char);
            if !sym.is_null() {
                let set_proc_info: SetProcessInfoFn = std::mem::transmute(sym);
                let state = ProcessPowerThrottlingState {
                    version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                    control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                    state_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                };
                let _ = set_proc_info(
                    proc_h,
                    PROCESS_POWER_THROTTLING,
                    (&state as *const ProcessPowerThrottlingState) as *const c_void,
                    std::mem::size_of::<ProcessPowerThrottlingState>() as u32,
                );
            }
        }
    }
}

pub fn install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join(APP_NAME);
    }
    PathBuf::from(APP_NAME)
}

pub fn legacy_install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("icue-tridentz-bridge");
    }
    PathBuf::from("icue-tridentz-bridge")
}

pub fn set_hkcu_autostart(exe_path: &Path) -> Result<(), String> {
    let subkey_w = to_wide(RUN_SUBKEY);
    let val_name_w = to_wide(AUTOSTART_VALUE_NAME);
    let command = format!("\"{}\"", exe_path.display());
    let command_w = to_wide(&command);

    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        );
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW(Run) fehlgeschlagen: Win32 Error {rc}"));
        }
        let byte_len = (command_w.len() * std::mem::size_of::<u16>()) as u32;
        let set_rc = RegSetValueExW(
            key,
            val_name_w.as_ptr(),
            0,
            REG_SZ,
            command_w.as_ptr() as *const u8,
            byte_len,
        );
        RegCloseKey(key);
        if set_rc != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW fehlgeschlagen: Win32 Error {set_rc}"));
        }
    }
    Ok(())
}

pub fn remove_hkcu_autostart() -> Result<bool, String> {
    let r1 = remove_hkcu_run_value(AUTOSTART_VALUE_NAME)?;
    let r2 = remove_hkcu_run_value(LEGACY_AUTOSTART_VALUE_NAME)?;
    Ok(r1 || r2)
}

fn remove_hkcu_run_value(value_name: &str) -> Result<bool, String> {
    let subkey_w = to_wide(RUN_SUBKEY);
    let val_name_w = to_wide(value_name);

    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        );
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW(Run) fehlgeschlagen: Win32 Error {rc}"));
        }
        let del_rc = RegDeleteValueW(key, val_name_w.as_ptr());
        RegCloseKey(key);
        match del_rc {
            ERROR_SUCCESS => Ok(true),
            ERROR_FILE_NOT_FOUND => Ok(false),
            err => Err(format!("RegDeleteValueW fehlgeschlagen: Win32 Error {err}")),
        }
    }
}

pub fn query_hkcu_autostart() -> Result<Option<String>, String> {
    let subkey_w = to_wide(RUN_SUBKEY);
    let val_name_w = to_wide(AUTOSTART_VALUE_NAME);

    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        );
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW(Run) fehlgeschlagen: Win32 Error {rc}"));
        }

        let mut val_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let q1 = RegQueryValueExW(
            key,
            val_name_w.as_ptr(),
            ptr::null_mut(),
            &mut val_type,
            ptr::null_mut(),
            &mut byte_len,
        );
        if q1 == ERROR_FILE_NOT_FOUND {
            RegCloseKey(key);
            return Ok(None);
        }
        if q1 != ERROR_SUCCESS {
            RegCloseKey(key);
            return Err(format!("RegQueryValueExW(size) fehlgeschlagen: Win32 Error {q1}"));
        }

        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut actual_len = (buf.len() * 2) as u32;
        let q2 = RegQueryValueExW(
            key,
            val_name_w.as_ptr(),
            ptr::null_mut(),
            &mut val_type,
            buf.as_mut_ptr() as *mut u8,
            &mut actual_len,
        );
        RegCloseKey(key);
        if q2 != ERROR_SUCCESS {
            return Err(format!("RegQueryValueExW(data) fehlgeschlagen: Win32 Error {q2}"));
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(Some(String::from_utf16_lossy(&buf[..end])))
    }
}

fn find_source_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe fehlgeschlagen: {e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "Konnte Verzeichnis der aktuellen EXE nicht ermitteln".to_string())?;
    Ok(dir.to_path_buf())
}

pub fn is_autostart_enabled() -> bool {
    matches!(query_hkcu_autostart(), Ok(Some(_)))
}

pub fn preferred_tray_exe_path() -> Result<PathBuf, String> {
    let installed = install_dir().join(TRAY_EXE_NAME);
    if installed.exists() {
        return Ok(installed);
    }
    let exe = std::env::current_exe().map_err(|e| format!("current_exe fehlgeschlagen: {e}"))?;
    if let Some(dir) = exe.parent() {
        let sibling = dir.join(TRAY_EXE_NAME);
        if sibling.exists() {
            return Ok(sibling);
        }
    }
    Ok(exe)
}

pub fn set_autostart_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        let _ = remove_hkcu_run_value(LEGACY_AUTOSTART_VALUE_NAME);
        let tray_path = preferred_tray_exe_path()?;
        set_hkcu_autostart(&tray_path)
    } else {
        let _ = remove_hkcu_autostart()?;
        Ok(())
    }
}

/// Installs binaries + SDK DLL into `%LOCALAPPDATA%\iCue Sync Connector\` and optionally registers HKCU Run autostart.
pub fn install_and_register(start_now: bool, enable_autostart: bool) -> Result<PathBuf, String> {
    let src_dir = find_source_dir()?;
    let dst_dir = install_dir();
    fs::create_dir_all(&dst_dir)
        .map_err(|e| format!("Konnte Zielordner {} nicht anlegen: {e}", dst_dir.display()))?;

    // Stop any running current or legacy tray instances cleanly before replacing binaries.
    for exe_name in [TRAY_EXE_NAME, LEGACY_TRAY_EXE_NAME] {
        let _ = Command::new("taskkill")
            .args(["/IM", exe_name, "/F"])
            .output();
    }
    std::thread::sleep(std::time::Duration::from_millis(250));

    let tray_src = src_dir.join(TRAY_EXE_NAME);
    let cli_src = src_dir.join(CLI_EXE_NAME);
    let dll_src = if src_dir.join(SDK_DLL_NAME).exists() {
        src_dir.join(SDK_DLL_NAME)
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("sdk")
            .join(SDK_DLL_NAME)
    };

    if !tray_src.exists() {
        return Err(format!("{} nicht gefunden unter {}", TRAY_EXE_NAME, tray_src.display()));
    }
    if !dll_src.exists() {
        return Err(format!("{} nicht gefunden unter {}", SDK_DLL_NAME, dll_src.display()));
    }

    let tray_dst = dst_dir.join(TRAY_EXE_NAME);
    let cli_dst = dst_dir.join(CLI_EXE_NAME);
    let dll_dst = dst_dir.join(SDK_DLL_NAME);

    fs::copy(&tray_src, &tray_dst)
        .map_err(|e| format!("Kopieren nach {} fehlgeschlagen: {e}", tray_dst.display()))?;
    if cli_src.exists() && cli_src != cli_dst {
        fs::copy(&cli_src, &cli_dst)
            .map_err(|e| format!("Kopieren nach {} fehlgeschlagen: {e}", cli_dst.display()))?;
    }
    fs::copy(&dll_src, &dll_dst)
        .map_err(|e| format!("Kopieren nach {} fehlgeschlagen: {e}", dll_dst.display()))?;

    let cfg_dst = dst_dir.join("config.toml");
    if !cfg_dst.exists() {
        let legacy_cfg = legacy_install_dir().join("config.toml");
        if legacy_cfg.exists() {
            fs::copy(&legacy_cfg, &cfg_dst)
                .map_err(|e| format!("Konnte Legacy-Config nicht migrieren: {e}"))?;
        } else {
            BridgeConfig::default().save(&cfg_dst)?;
        }
    }

    let _ = remove_hkcu_run_value(LEGACY_AUTOSTART_VALUE_NAME);
    if enable_autostart {
        set_hkcu_autostart(&tray_dst)?;
    } else {
        let _ = remove_hkcu_run_value(AUTOSTART_VALUE_NAME);
    }

    if start_now {
        start_tray_detached(&tray_dst, &dst_dir)?;
    }

    Ok(dst_dir)
}

pub fn start_tray_detached(tray_exe: &Path, working_dir: &Path) -> Result<(), String> {
    Command::new(tray_exe)
        .current_dir(working_dir)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| format!("Konnte {} nicht starten: {e}", tray_exe.display()))?;
    Ok(())
}

pub fn is_tray_running() -> bool {
    if let Ok(out) = Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {TRAY_EXE_NAME}"), "/NH"])
        .output()
    {
        let txt = String::from_utf8_lossy(&out.stdout);
        return txt.to_ascii_lowercase().contains(&TRAY_EXE_NAME.to_ascii_lowercase());
    }
    false
}

/// Checks if legacy RGB controllers (`LEDKeeper2.exe`, `hid.exe`) are still running and could fight over I2C/SMBus.
pub fn detect_conflicting_processes() -> Vec<&'static str> {
    let mut found = Vec::new();
    let Ok(out) = Command::new("tasklist").args(["/FO", "CSV", "/NH"]).output() else {
        return found;
    };
    let txt = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    for line in txt.lines() {
        let exe = line.split(',').next().unwrap_or("").trim_matches('"');
        if exe == "ledkeeper2.exe" && !found.contains(&"LEDKeeper2.exe") {
            found.push("LEDKeeper2.exe");
        } else if exe == "hid.exe" && !found.contains(&"hid.exe") {
            found.push("hid.exe");
        }
    }
    found
}
