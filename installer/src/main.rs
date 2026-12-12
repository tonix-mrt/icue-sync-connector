#![windows_subsystem = "windows"]

use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::thread;
use std::time::Duration;

const APP_NAME: &str = "iCue Sync Connector";
const APP_VERSION: &str = "1.2.10";
const PUBLISHER: &str = "Antonio Martorana";

const TRAY_EXE_NAME: &str = "icue-sync-connector-tray.exe";
const LEGACY_TRAY_EXE_NAME: &str = "icue-tridentz-tray.exe";
const CLI_EXE_NAME: &str = "icue-sync-connector.exe";
const SDK_DLL_NAME: &str = "iCUESDK.x64_2019.dll";
const UNINSTALL_EXE_NAME: &str = "uninstall.exe";

const AUTOSTART_RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const AUTOSTART_VALUE_NAME: &str = "iCueSyncConnector";
const LEGACY_AUTOSTART_VALUE_NAME: &str = "IcueTridentZBridge";
const UNINSTALL_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\iCueSyncConnector";

const PAYLOAD_TRAY_EXE: &[u8] = include_bytes!("../../target/release/icue-sync-connector-tray.exe");
const PAYLOAD_CLI_EXE: &[u8] = include_bytes!("../../target/release/icue-sync-connector.exe");
const PAYLOAD_SDK_DLL: &[u8] = include_bytes!("../../sdk/iCUESDK.x64_2019.dll");

const DEFAULT_CONFIG_TOML: &str = "\
mode = \"gradient\"
fps = 15
ram_rainbow_fps = 32
gpu_fps = 7
gpu_mode = \"auto\"
gpu_speed = \"auto\"
brightness = 100
sync_ram = true
ram_sync_dimms = true
ram_hw_resync_secs = 15
game_mode_hw_rainbow = true
sync_gpu = true
off_when_disabled = true
";

type HKEY = *mut c_void;
type HWND = *mut c_void;

const HKEY_CURRENT_USER: isize = -0x7FFF_FFFF; // 0x80000001
const KEY_SET_VALUE: u32 = 0x0002;
const KEY_WRITE: u32 = 0x20006;
const REG_SZ: u32 = 1;
const REG_DWORD: u32 = 4;
const ERROR_SUCCESS: i32 = 0;
const ERROR_FILE_NOT_FOUND: i32 = 2;

const MB_OK: u32 = 0x0000_0000;
const MB_OKCANCEL: u32 = 0x0000_0001;
const MB_YESNO: u32 = 0x0000_0004;
const MB_ICONERROR: u32 = 0x0000_0010;
const MB_ICONQUESTION: u32 = 0x0000_0020;
const MB_ICONINFORMATION: u32 = 0x0000_0040;
const IDCANCEL: i32 = 2;
const IDYES: i32 = 6;

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(
        h_wnd: HWND,
        lp_text: *const u16,
        lp_caption: *const u16,
        u_type: u32,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    fn RegCreateKeyExW(
        h_key: HKEY,
        lp_sub_key: *const u16,
        reserved: u32,
        lp_class: *const u16,
        dw_options: u32,
        sam_desired: u32,
        lp_security_attributes: *mut c_void,
        phk_result: *mut HKEY,
        lpdw_disposition: *mut u32,
    ) -> i32;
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
    fn RegDeleteKeyW(h_key: HKEY, lp_sub_key: *const u16) -> i32;
    fn RegCloseKey(h_key: HKEY) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn msg_box(text: &str, flags: u32) -> i32 {
    let text_w = to_wide(text);
    let title_w = to_wide(&format!("{APP_NAME} Setup v{APP_VERSION}"));
    unsafe { MessageBoxW(ptr::null_mut(), text_w.as_ptr(), title_w.as_ptr(), flags) }
}

fn install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join(APP_NAME);
    }
    PathBuf::from(APP_NAME)
}

fn legacy_install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("icue-tridentz-bridge");
    }
    PathBuf::from("icue-tridentz-bridge")
}

fn start_menu_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| {
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(APP_NAME)
    })
}

fn kill_running_instances() {
    for exe in [TRAY_EXE_NAME, LEGACY_TRAY_EXE_NAME] {
        let _ = Command::new("taskkill")
            .args(["/IM", exe, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    thread::sleep(Duration::from_millis(300));
}

fn reg_set_sz(key: HKEY, name: &str, val: &str) -> Result<(), String> {
    let name_w = to_wide(name);
    let val_w = to_wide(val);
    let byte_len = (val_w.len() * std::mem::size_of::<u16>()) as u32;
    let rc = unsafe {
        RegSetValueExW(
            key,
            name_w.as_ptr(),
            0,
            REG_SZ,
            val_w.as_ptr() as *const u8,
            byte_len,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) fehlgeschlagen (Win32 Error {rc})"));
    }
    Ok(())
}

fn reg_set_dword(key: HKEY, name: &str, val: u32) -> Result<(), String> {
    let name_w = to_wide(name);
    let bytes = val.to_le_bytes();
    let rc = unsafe {
        RegSetValueExW(
            key,
            name_w.as_ptr(),
            0,
            REG_DWORD,
            bytes.as_ptr(),
            bytes.len() as u32,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) fehlgeschlagen (Win32 Error {rc})"));
    }
    Ok(())
}

fn reg_delete_run_value(name: &str) -> Result<(), String> {
    let subkey_w = to_wide(AUTOSTART_RUN_SUBKEY);
    let val_w = to_wide(name);
    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegOpenKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        );
        if rc == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if rc != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW(Run) fehlgeschlagen (Win32 Error {rc})"));
        }
        let d_rc = RegDeleteValueW(key, val_w.as_ptr());
        RegCloseKey(key);
        if d_rc != ERROR_SUCCESS && d_rc != ERROR_FILE_NOT_FOUND {
            return Err(format!("RegDeleteValueW({name}) fehlgeschlagen (Win32 Error {d_rc})"));
        }
    }
    Ok(())
}

fn register_autostart(tray_exe: &Path) -> Result<(), String> {
    let subkey_w = to_wide(AUTOSTART_RUN_SUBKEY);
    let cmd = format!("\"{}\"", tray_exe.display());
    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_WRITE,
            ptr::null_mut(),
            &mut key,
            ptr::null_mut(),
        );
        if rc != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW(Run) fehlgeschlagen (Win32 Error {rc})"));
        }
        let res = reg_set_sz(key, AUTOSTART_VALUE_NAME, &cmd);
        RegCloseKey(key);
        res
    }
}

fn register_uninstall_entry(dir: &Path, tray_exe: &Path, uninstall_exe: &Path) -> Result<(), String> {
    let subkey_w = to_wide(UNINSTALL_SUBKEY);
    let uninstall_cmd = format!("\"{}\" --uninstall", uninstall_exe.display());
    let quiet_cmd = format!("\"{}\" --uninstall --silent", uninstall_exe.display());
    unsafe {
        let mut key: HKEY = ptr::null_mut();
        let rc = RegCreateKeyExW(
            HKEY_CURRENT_USER as HKEY,
            subkey_w.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_WRITE,
            ptr::null_mut(),
            &mut key,
            ptr::null_mut(),
        );
        if rc != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW(Uninstall) fehlgeschlagen (Win32 Error {rc})"));
        }
        let res = (|| -> Result<(), String> {
            reg_set_sz(key, "DisplayName", APP_NAME)?;
            reg_set_sz(key, "DisplayVersion", APP_VERSION)?;
            reg_set_sz(key, "Publisher", PUBLISHER)?;
            reg_set_sz(key, "InstallLocation", &dir.display().to_string())?;
            reg_set_sz(key, "DisplayIcon", &format!("{},0", tray_exe.display()))?;
            reg_set_sz(key, "UninstallString", &uninstall_cmd)?;
            reg_set_sz(key, "QuietUninstallString", &quiet_cmd)?;
            reg_set_dword(key, "NoModify", 1)?;
            reg_set_dword(key, "NoRepair", 1)?;
            Ok(())
        })();
        RegCloseKey(key);
        res
    }
}

fn create_shortcut(
    lnk_path: &Path,
    target_path: &Path,
    args: &str,
    work_dir: &Path,
    icon_path: &Path,
) {
    let ps_script = concat!(
        "$ws = New-Object -ComObject WScript.Shell; ",
        "$sc = $ws.CreateShortcut($env:ISC_LNK_PATH); ",
        "$sc.TargetPath = $env:ISC_TARGET_PATH; ",
        "if ($env:ISC_ARGS) { $sc.Arguments = $env:ISC_ARGS }; ",
        "$sc.WorkingDirectory = $env:ISC_WORKDIR; ",
        "$sc.IconLocation = $env:ISC_ICON_PATH; ",
        "$sc.Save()"
    );
    let _ = Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", ps_script])
        .env("ISC_LNK_PATH", lnk_path)
        .env("ISC_TARGET_PATH", target_path)
        .env("ISC_ARGS", args)
        .env("ISC_WORKDIR", work_dir)
        .env("ISC_ICON_PATH", icon_path)
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

fn create_start_menu_shortcuts(dir: &Path, tray_exe: &Path, uninstall_exe: &Path) {
    let Some(sm_dir) = start_menu_dir() else {
        return;
    };
    if fs::create_dir_all(&sm_dir).is_err() {
        return;
    }
    create_shortcut(
        &sm_dir.join(format!("{APP_NAME}.lnk")),
        tray_exe,
        "",
        dir,
        Path::new(&format!("{},0", tray_exe.display())),
    );
    create_shortcut(
        &sm_dir.join(format!("{APP_NAME} deinstallieren.lnk")),
        uninstall_exe,
        "--uninstall",
        dir,
        Path::new(&format!("{},0", uninstall_exe.display())),
    );
}

fn run_install(silent: bool, no_start: bool, mut enable_autostart: bool) -> Result<(), String> {
    let dst_dir = install_dir();
    if !silent {
        let prompt = format!(
            "{APP_NAME} v{APP_VERSION} wird installiert nach:\n{}\n\n\
            Enthalten:\n\
            • System-Tray Hintergrund-Connector + CLI\n\
            • Optionale Windows-Autostart-Einrichtung\n\
            • Startmenü-Verknüpfungen & Apps & Features Eintrag\n\n\
            Installation starten?",
            dst_dir.display()
        );
        if msg_box(&prompt, MB_OKCANCEL | MB_ICONINFORMATION) == IDCANCEL {
            return Ok(());
        }
        let auto_q = format!(
            "Soll {APP_NAME} automatisch mit Windows starten?\n\n\
            (Kann jederzeit im System-Tray unter 'Einstellungen' geändert werden.)"
        );
        enable_autostart = msg_box(&auto_q, MB_YESNO | MB_ICONQUESTION) == IDYES;
    }

    kill_running_instances();
    fs::create_dir_all(&dst_dir)
        .map_err(|e| format!("Konnte Zielordner {} nicht erstellen: {e}", dst_dir.display()))?;

    let tray_dst = dst_dir.join(TRAY_EXE_NAME);
    let cli_dst = dst_dir.join(CLI_EXE_NAME);
    let dll_dst = dst_dir.join(SDK_DLL_NAME);
    let uninstall_dst = dst_dir.join(UNINSTALL_EXE_NAME);

    fs::write(&tray_dst, PAYLOAD_TRAY_EXE)
        .map_err(|e| format!("Schreiben von {TRAY_EXE_NAME} fehlgeschlagen: {e}"))?;
    fs::write(&cli_dst, PAYLOAD_CLI_EXE)
        .map_err(|e| format!("Schreiben von {CLI_EXE_NAME} fehlgeschlagen: {e}"))?;
    fs::write(&dll_dst, PAYLOAD_SDK_DLL)
        .map_err(|e| format!("Schreiben von {SDK_DLL_NAME} fehlgeschlagen: {e}"))?;

    if let Ok(cur_exe) = std::env::current_exe() {
        if cur_exe != uninstall_dst {
            fs::copy(&cur_exe, &uninstall_dst)
                .map_err(|e| format!("Kopieren von {UNINSTALL_EXE_NAME} fehlgeschlagen: {e}"))?;
        }
    }

    let cfg_dst = dst_dir.join("config.toml");
    if !cfg_dst.exists() {
        let legacy_cfg = legacy_install_dir().join("config.toml");
        if legacy_cfg.exists() {
            fs::copy(&legacy_cfg, &cfg_dst)
                .map_err(|e| format!("Konnte bestehende config.toml nicht migrieren: {e}"))?;
        } else {
            fs::write(&cfg_dst, DEFAULT_CONFIG_TOML)
                .map_err(|e| format!("Konnte config.toml nicht anlegen: {e}"))?;
        }
    }

    let _ = reg_delete_run_value(LEGACY_AUTOSTART_VALUE_NAME);
    if enable_autostart {
        register_autostart(&tray_dst)?;
    } else {
        let _ = reg_delete_run_value(AUTOSTART_VALUE_NAME);
    }
    register_uninstall_entry(&dst_dir, &tray_dst, &uninstall_dst)?;
    create_start_menu_shortcuts(&dst_dir, &tray_dst, &uninstall_dst);

    if !no_start {
        Command::new(&tray_dst)
            .current_dir(&dst_dir)
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
            .spawn()
            .map_err(|e| format!("Konnte {TRAY_EXE_NAME} nicht starten: {e}"))?;
    }

    if !silent {
        let auto_note = if enable_autostart {
            "Autostart: aktiviert."
        } else {
            "Autostart: deaktiviert (im Tray unter 'Einstellungen' aktivierbar)."
        };
        let done_msg = format!(
            "{APP_NAME} v{APP_VERSION} wurde erfolgreich installiert!\n\n\
            Installationsordner:\n{}\n{auto_note}\n\n\
            {}",
            dst_dir.display(),
            if no_start {
                "Du kannst den Connector jetzt über das Startmenü starten."
            } else {
                "Der Connector läuft jetzt im System-Tray (neben der Uhr)."
            }
        );
        msg_box(&done_msg, MB_OK | MB_ICONINFORMATION);
    }

    Ok(())
}

fn run_uninstall(silent: bool) -> Result<(), String> {
    let dst_dir = install_dir();
    if !silent {
        let prompt = format!(
            "Möchtest du {APP_NAME} vollständig deinstallieren?\n\n\
            Es werden Autostart, Startmenü-Verknüpfungen und Dateien unter\n{}\nentfernt.",
            dst_dir.display()
        );
        if msg_box(&prompt, MB_YESNO | MB_ICONQUESTION) != IDYES {
            return Ok(());
        }
    }

    kill_running_instances();
    let _ = reg_delete_run_value(AUTOSTART_VALUE_NAME);
    let _ = reg_delete_run_value(LEGACY_AUTOSTART_VALUE_NAME);

    let subkey_w = to_wide(UNINSTALL_SUBKEY);
    unsafe {
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER as HKEY, subkey_w.as_ptr());
    }

    if let Some(sm_dir) = start_menu_dir() {
        let _ = fs::remove_dir_all(sm_dir);
    }

    for f in [
        TRAY_EXE_NAME,
        CLI_EXE_NAME,
        SDK_DLL_NAME,
        "config.toml",
        "connector.log",
        "bridge.log",
    ] {
        let _ = fs::remove_file(dst_dir.join(f));
    }

    if dst_dir.exists() {
        let cleanup_cmd = format!("ping 127.0.0.1 -n 3 > nul & rmdir /S /Q \"{}\"", dst_dir.display());
        let _ = Command::new("cmd.exe")
            .args(["/C", &cleanup_cmd])
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn();
    }

    if !silent {
        msg_box(
            &format!("{APP_NAME} wurde erfolgreich deinstalliert."),
            MB_OK | MB_ICONINFORMATION,
        );
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut silent = false;
    let mut no_start = false;
    let mut no_autostart = false;
    let mut uninstall = false;

    for a in args.iter().skip(1) {
        let low = a.to_ascii_lowercase();
        match low.as_str() {
            "--silent" | "/s" | "-s" => silent = true,
            "--no-start" | "/nostart" => no_start = true,
            "--no-autostart" | "/noautostart" => no_autostart = true,
            "--uninstall" | "/u" | "-u" => uninstall = true,
            _ => {}
        }
    }

    let res = if uninstall {
        run_uninstall(silent)
    } else {
        run_install(silent, no_start, !no_autostart)
    };

    if let Err(e) = res {
        if !silent {
            msg_box(&format!("Fehler:\n{e}"), MB_OK | MB_ICONERROR);
        }
        std::process::exit(1);
    }
}
