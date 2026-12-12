use crate::autostart;
use crate::config::{GpuSpeedSetting, GpuSyncMode};
use crate::logging;
use crate::mapper::MappingMode;
use crate::sync_engine;
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub struct SharedSyncState {
    pub running: AtomicBool,
    pub paused: AtomicBool,
    pub display_off: AtomicBool,
    pub session_locked: AtomicBool,
    pub force_refresh: AtomicBool,
    pub ram_refresh_requested: AtomicBool,
    pub device_switch_requested: AtomicBool,
    pub device_list_refresh_requested: AtomicBool,
    pub save_gpu_off_requested: AtomicBool,
    pub settings_version: AtomicU64,
    pub settings: Mutex<SyncRuntimeSettings>,
    pub status_text: Mutex<String>,
    pub active_device: Mutex<String>,
    pub available_devices: Mutex<Vec<(String, usize)>>,
    pub gpu_name: Mutex<Option<String>>,
    pub config_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct SyncRuntimeSettings {
    pub device_filter: Option<String>,
    pub mode: MappingMode,
    pub brightness: u8,
    pub fps: u32,
    pub ram_rainbow_fps: u32,
    pub gpu_fps: u32,
    pub gpu_mode: GpuSyncMode,
    pub gpu_speed: GpuSpeedSetting,
    pub sync_ram: bool,
    pub ram_sync_dimms: bool,
    pub ram_hw_resync_secs: u32,
    pub game_mode_hw_rainbow: bool,
    pub sync_gpu: bool,
    pub off_when_disabled: bool,
}

impl SharedSyncState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device_filter: Option<String>,
        mode: MappingMode,
        brightness: u8,
        fps: u32,
        ram_rainbow_fps: u32,
        gpu_fps: u32,
        gpu_mode: GpuSyncMode,
        gpu_speed: GpuSpeedSetting,
        sync_ram: bool,
        ram_sync_dimms: bool,
        ram_hw_resync_secs: u32,
        game_mode_hw_rainbow: bool,
        sync_gpu: bool,
        off_when_disabled: bool,
        config_path: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self {
            running: AtomicBool::new(true),
            paused: AtomicBool::new(false),
            display_off: AtomicBool::new(false),
            session_locked: AtomicBool::new(false),
            force_refresh: AtomicBool::new(false),
            ram_refresh_requested: AtomicBool::new(false),
            device_switch_requested: AtomicBool::new(false),
            device_list_refresh_requested: AtomicBool::new(false),
            save_gpu_off_requested: AtomicBool::new(false),
            settings_version: AtomicU64::new(1),
            settings: Mutex::new(SyncRuntimeSettings {
                device_filter,
                mode,
                brightness,
                fps,
                ram_rainbow_fps: ram_rainbow_fps.clamp(15, 60),
                gpu_fps: gpu_fps.clamp(1, 30),
                gpu_mode,
                gpu_speed,
                sync_ram,
                ram_sync_dimms,
                ram_hw_resync_secs,
                game_mode_hw_rainbow,
                sync_gpu,
                off_when_disabled,
            }),
            status_text: Mutex::new("Initialisiere...".to_string()),
            active_device: Mutex::new(String::new()),
            available_devices: Mutex::new(Vec::new()),
            gpu_name: Mutex::new(None),
            config_path,
        })
    }

    pub fn bump_settings_version(&self) {
        self.settings_version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn is_effectively_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
            || self.display_off.load(Ordering::Relaxed)
            || self.session_locked.load(Ordering::Relaxed)
    }

    pub fn take_device_list_refresh_requested(&self) -> bool {
        self.device_list_refresh_requested
            .swap(false, Ordering::AcqRel)
    }

    pub fn set_gpu_name(&self, name: Option<String>) {
        if let Ok(mut g) = self.gpu_name.lock() {
            *g = name;
        }
    }

    pub fn set_status(&self, msg: impl Into<String>) {
        if let Ok(mut s) = self.status_text.lock() {
            *s = msg.into();
        }
    }

    pub fn set_active_device(&self, name: impl Into<String>) {
        if let Ok(mut s) = self.active_device.lock() {
            *s = name.into();
        }
    }

    pub fn set_available_devices(&self, devs: Vec<(String, usize)>) {
        if let Ok(mut d) = self.available_devices.lock() {
            *d = devs;
        }
    }

    pub fn take_force_refresh(&self) -> bool {
        self.force_refresh.swap(false, Ordering::AcqRel)
    }

    pub fn take_ram_refresh_requested(&self) -> bool {
        self.ram_refresh_requested.swap(false, Ordering::AcqRel)
    }

    pub fn take_device_switch_requested(&self) -> bool {
        self.device_switch_requested.swap(false, Ordering::AcqRel)
    }

    pub fn take_save_gpu_off_requested(&self) -> bool {
        self.save_gpu_off_requested.swap(false, Ordering::AcqRel)
    }
}

type HWND = *mut c_void;
type HINSTANCE = *mut c_void;
type HICON = *mut c_void;
type HCURSOR = *mut c_void;
type HBRUSH = *mut c_void;
type HMENU = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;

const WM_DESTROY: u32 = 0x0002;
const WM_COMMAND: u32 = 0x0111;
const WM_POWERBROADCAST: u32 = 0x0218;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
const PBT_POWERSETTINGCHANGE: usize = 0x8013;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;

/// `GUID_CONSOLE_DISPLAY_STATE` (`{6FE69556-704A-47A0-8F24-C28D936FDA47}`)
const GUID_CONSOLE_DISPLAY_STATE: [u8; 16] = [
    0x56, 0x95, 0xE6, 0x6F, 0x4A, 0x70, 0xA0, 0x47, 0x8F, 0x24, 0xC2, 0x8D, 0x93, 0x6F, 0xDA,
    0x47,
];

#[repr(C)]
struct PowerBroadcastSetting {
    power_setting: [u8; 16],
    data_length: u32,
    data: [u8; 1],
}
const WM_USER: u32 = 0x0400;
const WM_TRAYICON: u32 = WM_USER + 1;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_NULL: u32 = 0x0000;

const NIM_ADD: u32 = 0x0000_0000;
const NIM_DELETE: u32 = 0x0000_0002;
const NIF_MESSAGE: u32 = 0x0000_0001;
const NIF_ICON: u32 = 0x0000_0002;
const NIF_TIP: u32 = 0x0000_0004;

const MF_STRING: u32 = 0x0000_0000;
const MF_GRAYED: u32 = 0x0000_0001;
const MF_DISABLED: u32 = 0x0000_0002;
const MF_CHECKED: u32 = 0x0000_0008;
const MF_POPUP: u32 = 0x0000_0010;
const MF_SEPARATOR: u32 = 0x0000_0800;

const TPM_BOTTOMALIGN: u32 = 0x0020;
const TPM_LEFTALIGN: u32 = 0x0000;
const TPM_RIGHTBUTTON: u32 = 0x0002;

const IDI_APPLICATION: *const u16 = 32512 as *const u16;
const IDC_ARROW: *const u16 = 32512 as *const u16;
const IMAGE_ICON: u32 = 1;
const LR_DEFAULTCOLOR: u32 = 0x0000_0000;
const GWLP_USERDATA: i32 = -21;

const CMD_TOGGLE_PAUSE: usize = 1001;
const CMD_TOGGLE_RAM: usize = 1002;
const CMD_TOGGLE_GPU: usize = 1003;
const CMD_TOGGLE_OFF_WHEN_DISABLED: usize = 1004;
const CMD_TOGGLE_AUTOSTART: usize = 1005;
const CMD_TOGGLE_RAM_SYNC_DIMMS: usize = 1006;
const CMD_RAM_RESYNC_DIMMS: usize = 1007;
const CMD_TOGGLE_GAME_MODE: usize = 1008;
const CMD_MODE_GRADIENT: usize = 1010;
const CMD_MODE_AVERAGE: usize = 1011;
const CMD_MODE_MIRROR: usize = 1012;
const CMD_MODE_RAINBOW_BAR: usize = 1013;
const CMD_RAM_FPS_20: usize = 1014;
const CMD_RAM_FPS_24: usize = 1015;
const CMD_RAM_FPS_32: usize = 1016;
const CMD_RAM_FPS_40: usize = 1017;
const CMD_RAM_FPS_50: usize = 1018;
const CMD_RAM_HW_RESYNC_OFF: usize = 1060;
const CMD_RAM_HW_RESYNC_10: usize = 1061;
const CMD_RAM_HW_RESYNC_15: usize = 1062;
const CMD_RAM_HW_RESYNC_30: usize = 1063;
const CMD_RAM_HW_RESYNC_60: usize = 1064;
const CMD_BRIGHT_100: usize = 1020;
const CMD_BRIGHT_75: usize = 1021;
const CMD_BRIGHT_50: usize = 1022;
const CMD_BRIGHT_25: usize = 1023;
const CMD_GPU_FPS_5: usize = 1030;
const CMD_GPU_FPS_7: usize = 1031;
const CMD_GPU_FPS_8: usize = 1032;
const CMD_GPU_FPS_10: usize = 1033;
const CMD_GPU_FPS_12: usize = 1034;
const CMD_GPU_FPS_15: usize = 1035;
const CMD_GPU_SAVE_OFF: usize = 1036;
const CMD_GPU_MODE_AUTO: usize = 1040;
const CMD_GPU_MODE_HW_RAINBOW: usize = 1041;
const CMD_GPU_MODE_HW_MAGIC: usize = 1042;
const CMD_GPU_MODE_LIVE: usize = 1043;
const CMD_GPU_SPEED_AUTO: usize = 1050;
const CMD_GPU_SPEED_SLOW: usize = 1051;
const CMD_GPU_SPEED_MID: usize = 1052;
const CMD_GPU_SPEED_FAST: usize = 1053;
const CMD_DEV_AUTO: usize = 1100;
const CMD_DEV_BASE: usize = 1101;
const CMD_DEV_MAX: usize = 1199;
const CMD_QUIT: usize = 1099;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    lpfn_wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: HINSTANCE,
    h_icon: HICON,
    h_cursor: HCURSOR,
    hbr_background: HBRUSH,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
    h_icon_sm: HICON,
}

#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: HWND,
    message: u32,
    w_param: WPARAM,
    l_param: LPARAM,
    time: u32,
    pt: Point,
}

#[repr(C)]
struct NotifyIconDataW {
    cb_size: u32,
    h_wnd: HWND,
    u_id: u32,
    u_flags: u32,
    u_callback_message: u32,
    h_icon: HICON,
    sz_tip: [u16; 128],
    dw_state: u32,
    dw_state_mask: u32,
    sz_info: [u16; 256],
    u_timeout_or_version: u32,
    sz_info_title: [u16; 64],
    dw_info_flags: u32,
    guid_item: [u8; 16],
    h_balloon_icon: HICON,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> HINSTANCE;
    fn GetModuleHandleA(lp_module_name: *const c_char) -> HINSTANCE;
    fn LoadLibraryA(lp_lib_file_name: *const c_char) -> HINSTANCE;
    fn FreeLibrary(h_lib_module: HINSTANCE) -> i32;
    fn GetProcAddress(h_module: HINSTANCE, lp_proc_name: *const c_char) -> *const c_void;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassExW(lpwcx: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        dw_ex_style: u32,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: u32,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        h_wnd_parent: HWND,
        h_menu: HMENU,
        h_instance: HINSTANCE,
        lp_param: *mut c_void,
    ) -> HWND;
    fn DestroyWindow(h_wnd: HWND) -> i32;
    fn DefWindowProcW(h_wnd: HWND, msg: u32, w_param: WPARAM, l_param: LPARAM) -> LRESULT;
    fn PostQuitMessage(n_exit_code: i32);
    fn GetMessageW(lp_msg: *mut Msg, h_wnd: HWND, w_msg_filter_min: u32, w_msg_filter_max: u32) -> i32;
    fn TranslateMessage(lp_msg: *const Msg) -> i32;
    fn DispatchMessageW(lp_msg: *const Msg) -> LRESULT;
    fn PostMessageW(h_wnd: HWND, msg: u32, w_param: WPARAM, l_param: LPARAM) -> i32;
    fn LoadIconW(h_instance: HINSTANCE, lp_icon_name: *const u16) -> HICON;
    fn LoadImageW(
        h_inst: HINSTANCE,
        name: *const u16,
        img_type: u32,
        cx: i32,
        cy: i32,
        fu_load: u32,
    ) -> HICON;
    fn LoadCursorW(h_instance: HINSTANCE, lp_cursor_name: *const u16) -> HCURSOR;
    fn CreateIcon(
        h_instance: HINSTANCE,
        n_width: i32,
        n_height: i32,
        c_planes: u8,
        c_bits_pixel: u8,
        lpb_and_bits: *const u8,
        lpb_xor_bits: *const u8,
    ) -> HICON;
    fn DestroyIcon(h_icon: HICON) -> i32;
    fn CreatePopupMenu() -> HMENU;
    fn DestroyMenu(h_menu: HMENU) -> i32;
    fn AppendMenuW(h_menu: HMENU, u_flags: u32, u_id_new_item: usize, lp_new_item: *const u16) -> i32;
    fn TrackPopupMenu(
        h_menu: HMENU,
        u_flags: u32,
        x: i32,
        y: i32,
        n_reserved: i32,
        h_wnd: HWND,
        prc_rect: *const c_void,
    ) -> i32;
    fn GetCursorPos(lp_point: *mut Point) -> i32;
    fn SetForegroundWindow(h_wnd: HWND) -> i32;
    fn SetWindowLongPtrW(h_wnd: HWND, n_index: i32, dw_new_long: isize) -> isize;
    fn GetWindowLongPtrW(h_wnd: HWND, n_index: i32) -> isize;
}

#[link(name = "shell32")]
extern "system" {
    fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Loads the multi-size embedded PE icon resource (#1), or falls back to a crisp procedural sync ring icon.
unsafe fn load_app_icons(h_instance: HINSTANCE) -> (HICON, HICON, bool) {
    let res_id = 1usize as *const u16;
    let large = LoadImageW(h_instance, res_id, IMAGE_ICON, 32, 32, LR_DEFAULTCOLOR);
    let small = LoadImageW(h_instance, res_id, IMAGE_ICON, 16, 16, LR_DEFAULTCOLOR);
    if !large.is_null() && !small.is_null() {
        return (large, small, true);
    }
    if !large.is_null() {
        DestroyIcon(large);
    }
    if !small.is_null() {
        DestroyIcon(small);
    }
    let fallback = create_fallback_sync_icon(h_instance);
    if !fallback.is_null() {
        (fallback, fallback, true)
    } else {
        let app = LoadIconW(ptr::null_mut(), IDI_APPLICATION);
        (app, app, false)
    }
}

/// Builds a procedural 16x16 BGRA fallback RGB sync-ring icon when no PE icon resource is embedded.
unsafe fn create_fallback_sync_icon(h_instance: HINSTANCE) -> HICON {
    let mut xor_bits = vec![0u8; 16 * 16 * 4];
    let and_bits = vec![0u8; 16 * 16 / 8];
    for y in 0..16 {
        for x in 0..16 {
            let idx = (y * 16 + x) * 4;
            let dx = x as f32 - 7.5;
            let dy = y as f32 - 7.5;
            let r_dist = (dx * dx + dy * dy).sqrt();
            if r_dist > 7.6 {
                continue;
            }
            if (3.6..=5.8).contains(&r_dist) {
                let ang = (dy.atan2(dx) + std::f32::consts::PI) / (2.0 * std::f32::consts::PI);
                let (r, g, b) = if ang < 0.33 {
                    (0u8, 225u8, 255u8)
                } else if ang < 0.66 {
                    (190u8, 60u8, 245u8)
                } else {
                    (255u8, 165u8, 20u8)
                };
                xor_bits[idx] = b;
                xor_bits[idx + 1] = g;
                xor_bits[idx + 2] = r;
                xor_bits[idx + 3] = 255;
            } else if r_dist <= 1.7 {
                xor_bits[idx] = 255;
                xor_bits[idx + 1] = 245;
                xor_bits[idx + 2] = 210;
                xor_bits[idx + 3] = 255;
            } else {
                xor_bits[idx] = 36;
                xor_bits[idx + 1] = 24;
                xor_bits[idx + 2] = 20;
                xor_bits[idx + 3] = 255;
            }
        }
    }
    CreateIcon(h_instance, 16, 16, 1, 32, and_bits.as_ptr(), xor_bits.as_ptr())
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAYICON => {
            let event = (lparam & 0xFFFF) as u32;
            if event == WM_RBUTTONUP {
                if let Some(shared) = get_shared(hwnd) {
                    shared
                        .device_list_refresh_requested
                        .store(true, Ordering::Release);
                }
                show_context_menu(hwnd);
            } else if event == WM_LBUTTONDBLCLK {
                if let Some(shared) = get_shared(hwnd) {
                    let was = shared.paused.load(Ordering::Relaxed);
                    shared.paused.store(!was, Ordering::Relaxed);
                    if was {
                        shared.force_refresh.store(true, Ordering::Release);
                    }
                }
            }
            0
        }
        WM_POWERBROADCAST => {
            if matches!(wparam, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                if let Some(shared) = get_shared(hwnd) {
                    shared.display_off.store(false, Ordering::Release);
                    shared.force_refresh.store(true, Ordering::Release);
                }
            } else if wparam == PBT_POWERSETTINGCHANGE && lparam != 0 {
                let pbs = &*(lparam as *const PowerBroadcastSetting);
                if pbs.power_setting == GUID_CONSOLE_DISPLAY_STATE && pbs.data_length >= 1 {
                    if let Some(shared) = get_shared(hwnd) {
                        let state = pbs.data[0];
                        if state == 0 {
                            if !shared.display_off.swap(true, Ordering::AcqRel) {
                                logging::log_info(
                                    "Display ausgeschaltet – pausiere Sync zum Stromsparen.",
                                );
                            }
                        } else if shared.display_off.swap(false, Ordering::AcqRel) {
                            shared.force_refresh.store(true, Ordering::Release);
                            logging::log_info(
                                "Display eingeschaltet – setze Sync fort.",
                            );
                        }
                    }
                }
            }
            1
        }
        WM_WTSSESSION_CHANGE => {
            if let Some(shared) = get_shared(hwnd) {
                if wparam == WTS_SESSION_LOCK {
                    if !shared.session_locked.swap(true, Ordering::AcqRel) {
                        logging::log_info("Windows gesperrt – pausiere Sync.");
                    }
                } else if wparam == WTS_SESSION_UNLOCK
                    && shared.session_locked.swap(false, Ordering::AcqRel)
                {
                    shared.force_refresh.store(true, Ordering::Release);
                    logging::log_info("Windows entsperrt – setze Sync fort.");
                }
            }
            0
        }
        WM_COMMAND => {
            let cmd = wparam & 0xFFFF;
            if let Some(shared) = get_shared(hwnd) {
                let mut changed = false;
                match cmd {
                    CMD_TOGGLE_PAUSE => {
                        let was = shared.paused.load(Ordering::Relaxed);
                        shared.paused.store(!was, Ordering::Relaxed);
                        if was {
                            shared.force_refresh.store(true, Ordering::Release);
                        }
                    }
                    CMD_TOGGLE_RAM => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.sync_ram = !s.sync_ram;
                            if s.sync_ram {
                                shared.ram_refresh_requested.store(true, Ordering::Release);
                            }
                            changed = true;
                        }
                    }
                    CMD_TOGGLE_RAM_SYNC_DIMMS => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.ram_sync_dimms = !s.ram_sync_dimms;
                            logging::log_info(&format!(
                                "RAM DIMM-Synchronisation im Tray auf '{}' gestellt.",
                                if s.ram_sync_dimms {
                                    "Synchron (gleiches Muster)"
                                } else {
                                    "Durchgehend (kombiniert)"
                                }
                            ));
                            shared.ram_refresh_requested.store(true, Ordering::Release);
                            changed = true;
                        }
                    }
                    CMD_RAM_RESYNC_DIMMS => {
                        logging::log_info(
                            "Manuelle RAM-DIMM-Synchronisation im Tray ausgelöst.",
                        );
                        shared.ram_refresh_requested.store(true, Ordering::Release);
                    }
                    CMD_TOGGLE_GPU => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.sync_gpu = !s.sync_gpu;
                            if s.sync_gpu {
                                shared.force_refresh.store(true, Ordering::Release);
                            }
                            changed = true;
                        }
                    }
                    CMD_TOGGLE_OFF_WHEN_DISABLED => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.off_when_disabled = !s.off_when_disabled;
                            logging::log_info(&format!(
                                "Standard bei deaktiviertem Sync im Tray auf '{}' gestellt.",
                                if s.off_when_disabled {
                                    "LEDs aus"
                                } else {
                                    "Letzte Farbe halten"
                                }
                            ));
                            shared.force_refresh.store(true, Ordering::Release);
                            changed = true;
                        }
                    }
                    CMD_TOGGLE_AUTOSTART => {
                        let next_state = !autostart::is_autostart_enabled();
                        match autostart::set_autostart_enabled(next_state) {
                            Ok(()) => logging::log_info(&format!(
                                "Windows-Autostart im Tray {}.",
                                if next_state { "aktiviert" } else { "deaktiviert" }
                            )),
                            Err(e) => logging::log_error(&format!(
                                "Windows-Autostart konnte nicht geändert werden: {e}"
                            )),
                        }
                    }
                    CMD_TOGGLE_GAME_MODE => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.game_mode_hw_rainbow = !s.game_mode_hw_rainbow;
                            logging::log_info(&format!(
                                "Vollbild-/Game-Modus (Hardware-Rainbow) im Tray {}.",
                                if s.game_mode_hw_rainbow {
                                    "aktiviert"
                                } else {
                                    "deaktiviert"
                                }
                            ));
                            shared.ram_refresh_requested.store(true, Ordering::Release);
                            changed = true;
                        }
                    }
                    CMD_GPU_SAVE_OFF => {
                        shared.save_gpu_off_requested.store(true, Ordering::Release);
                    }
                    CMD_MODE_GRADIENT => changed = set_mode(shared, MappingMode::Gradient),
                    CMD_MODE_AVERAGE => changed = set_mode(shared, MappingMode::Average),
                    CMD_MODE_MIRROR => changed = set_mode(shared, MappingMode::Mirror),
                    CMD_MODE_RAINBOW_BAR => changed = set_mode(shared, MappingMode::RainbowBar),
                    CMD_RAM_FPS_20 => changed = set_ram_rainbow_fps(shared, 20),
                    CMD_RAM_FPS_24 => changed = set_ram_rainbow_fps(shared, 24),
                    CMD_RAM_FPS_32 => changed = set_ram_rainbow_fps(shared, 32),
                    CMD_RAM_FPS_40 => changed = set_ram_rainbow_fps(shared, 40),
                    CMD_RAM_FPS_50 => changed = set_ram_rainbow_fps(shared, 50),
                    CMD_RAM_HW_RESYNC_OFF => changed = set_ram_hw_resync_secs(shared, 0),
                    CMD_RAM_HW_RESYNC_10 => changed = set_ram_hw_resync_secs(shared, 10),
                    CMD_RAM_HW_RESYNC_15 => changed = set_ram_hw_resync_secs(shared, 15),
                    CMD_RAM_HW_RESYNC_30 => changed = set_ram_hw_resync_secs(shared, 30),
                    CMD_RAM_HW_RESYNC_60 => changed = set_ram_hw_resync_secs(shared, 60),
                    CMD_BRIGHT_100 => changed = set_brightness(shared, 100),
                    CMD_BRIGHT_75 => changed = set_brightness(shared, 75),
                    CMD_BRIGHT_50 => changed = set_brightness(shared, 50),
                    CMD_BRIGHT_25 => changed = set_brightness(shared, 25),
                    CMD_GPU_FPS_5 => changed = set_gpu_fps(shared, 5),
                    CMD_GPU_FPS_7 => changed = set_gpu_fps(shared, 7),
                    CMD_GPU_FPS_8 => changed = set_gpu_fps(shared, 8),
                    CMD_GPU_FPS_10 => changed = set_gpu_fps(shared, 10),
                    CMD_GPU_FPS_12 => changed = set_gpu_fps(shared, 12),
                    CMD_GPU_FPS_15 => changed = set_gpu_fps(shared, 15),
                    CMD_GPU_MODE_AUTO => changed = set_gpu_mode(shared, GpuSyncMode::Auto),
                    CMD_GPU_MODE_HW_RAINBOW => {
                        changed = set_gpu_mode(shared, GpuSyncMode::HardwareRainbow)
                    }
                    CMD_GPU_MODE_HW_MAGIC => {
                        changed = set_gpu_mode(shared, GpuSyncMode::HardwareMagic)
                    }
                    CMD_GPU_MODE_LIVE => changed = set_gpu_mode(shared, GpuSyncMode::Live),
                    CMD_GPU_SPEED_AUTO => changed = set_gpu_speed(shared, GpuSpeedSetting::Auto),
                    CMD_GPU_SPEED_SLOW => changed = set_gpu_speed(shared, GpuSpeedSetting::Slow),
                    CMD_GPU_SPEED_MID => changed = set_gpu_speed(shared, GpuSpeedSetting::Mid),
                    CMD_GPU_SPEED_FAST => changed = set_gpu_speed(shared, GpuSpeedSetting::Fast),
                    CMD_DEV_AUTO => {
                        if let Ok(mut s) = shared.settings.lock() {
                            s.device_filter = None;
                            changed = true;
                        }
                        shared.device_switch_requested.store(true, Ordering::Release);
                    }
                    c if (CMD_DEV_BASE..=CMD_DEV_MAX).contains(&c) => {
                        let idx = c - CMD_DEV_BASE;
                        let picked = shared
                            .available_devices
                            .lock()
                            .ok()
                            .and_then(|devs| devs.get(idx).map(|(m, _)| m.clone()));
                        if let Some(model) = picked {
                            if let Ok(mut s) = shared.settings.lock() {
                                s.device_filter = Some(model);
                                changed = true;
                            }
                            shared.device_switch_requested.store(true, Ordering::Release);
                        }
                    }
                    CMD_QUIT => {
                        shared.running.store(false, Ordering::Relaxed);
                        DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                if changed {
                    shared.bump_settings_version();
                    if let Ok(s) = shared.settings.lock() {
                        sync_engine::persist_settings(&shared.config_path, &s);
                    }
                }
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn set_mode(shared: &SharedSyncState, mode: MappingMode) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        s.mode = mode;
        shared.ram_refresh_requested.store(true, Ordering::Release);
        logging::log_info(&format!("RAM-Modus im Tray auf '{}' gestellt.", mode.label()));
        return true;
    }
    false
}

fn set_ram_rainbow_fps(shared: &SharedSyncState, fps: u32) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        let clamped = fps.clamp(15, 60);
        s.ram_rainbow_fps = clamped;
        shared.ram_refresh_requested.store(true, Ordering::Release);
        logging::log_info(&format!(
            "RAM-Laufleisten-FPS im Tray auf {} FPS gestellt.",
            clamped
        ));
        return true;
    }
    false
}

fn set_ram_hw_resync_secs(shared: &SharedSyncState, secs: u32) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        s.ram_hw_resync_secs = secs;
        shared.ram_refresh_requested.store(true, Ordering::Release);
        if secs == 0 {
            logging::log_info("RAM Hardware Auto-Resync im Tray deaktiviert.");
        } else {
            logging::log_info(&format!(
                "RAM Hardware Auto-Resync im Tray auf alle {} s gestellt.",
                secs
            ));
        }
        return true;
    }
    false
}

fn set_brightness(shared: &SharedSyncState, val: u8) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        s.brightness = val;
        return true;
    }
    false
}

fn set_gpu_fps(shared: &SharedSyncState, val: u32) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        let clamped = val.clamp(1, 30);
        s.gpu_fps = clamped;
        shared.force_refresh.store(true, Ordering::Release);
        logging::log_info(&format!(
            "GPU-Aktualisierungsrate im Tray auf {} Hz gestellt.",
            clamped
        ));
        return true;
    }
    false
}

fn set_gpu_mode(shared: &SharedSyncState, mode: GpuSyncMode) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        s.gpu_mode = mode;
        shared.force_refresh.store(true, Ordering::Release);
        logging::log_info(&format!("GPU-Modus im Tray auf '{}' gestellt.", mode.label()));
        return true;
    }
    false
}

fn set_gpu_speed(shared: &SharedSyncState, speed: GpuSpeedSetting) -> bool {
    if let Ok(mut s) = shared.settings.lock() {
        s.gpu_speed = speed;
        shared.force_refresh.store(true, Ordering::Release);
        logging::log_info(&format!(
            "GPU-Effekt-Tempo im Tray auf '{}' gestellt.",
            speed.label()
        ));
        return true;
    }
    false
}

unsafe fn get_shared<'a>(hwnd: HWND) -> Option<&'a SharedSyncState> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SharedSyncState;
    if ptr.is_null() {
        None
    } else {
        Some(&*ptr)
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let Some(shared) = get_shared(hwnd) else {
        return;
    };
    let paused = shared.paused.load(Ordering::Relaxed);
    let (
        device_filter,
        mode,
        brightness,
        ram_rainbow_fps,
        gpu_fps,
        gpu_mode,
        gpu_speed,
        sync_ram,
        ram_sync_dimms,
        ram_hw_resync_secs,
        game_mode_hw_rainbow,
        sync_gpu,
        off_when_disabled,
    ) = shared
        .settings
        .lock()
        .map(|s| {
            (
                s.device_filter.clone(),
                s.mode,
                s.brightness,
                s.ram_rainbow_fps,
                s.gpu_fps,
                s.gpu_mode,
                s.gpu_speed,
                s.sync_ram,
                s.ram_sync_dimms,
                s.ram_hw_resync_secs,
                s.game_mode_hw_rainbow,
                s.sync_gpu,
                s.off_when_disabled,
            )
        })
        .unwrap_or((
            None,
            MappingMode::Gradient,
            100,
            32,
            7,
            GpuSyncMode::Auto,
            GpuSpeedSetting::Auto,
            true,
            true,
            15,
            true,
            true,
            true,
        ));
    let gpu_name = shared.gpu_name.lock().ok().and_then(|g| g.clone());
    let status = shared
        .status_text
        .lock()
        .map(|s| s.clone())
        .unwrap_or_else(|_| "Aktiv".to_string());
    let devices = shared
        .available_devices
        .lock()
        .map(|d| d.clone())
        .unwrap_or_default();

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }

    let status_line = to_wide(&format!(
        "iCue Sync Connector v{} – {}",
        env!("CARGO_PKG_VERSION"),
        if paused { "Pausiert" } else { status.as_str() }
    ));
    AppendMenuW(menu, MF_STRING | MF_GRAYED | MF_DISABLED, 0, status_line.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    let pause_label = to_wide(if paused { "Sync fortsetzen" } else { "Sync pausieren" });
    AppendMenuW(menu, MF_STRING, CMD_TOGGLE_PAUSE, pause_label.as_ptr());
    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    // Source device submenu
    let dev_submenu = CreatePopupMenu();
    if !dev_submenu.is_null() {
        let auto_flag = MF_STRING | if device_filter.is_none() { MF_CHECKED } else { 0 };
        let auto_lbl = to_wide("Automatisch (meiste LEDs)");
        AppendMenuW(dev_submenu, auto_flag, CMD_DEV_AUTO, auto_lbl.as_ptr());
        if !devices.is_empty() {
            AppendMenuW(dev_submenu, MF_SEPARATOR, 0, ptr::null());
            for (i, (model, leds)) in devices.iter().take(90).enumerate() {
                let checked = device_filter
                    .as_deref()
                    .is_some_and(|f| model.to_ascii_lowercase().contains(&f.to_ascii_lowercase()));
                let flag = MF_STRING | if checked { MF_CHECKED } else { 0 };
                let lbl = to_wide(&format!("{model} ({leds} LEDs)"));
                AppendMenuW(dev_submenu, flag, CMD_DEV_BASE + i, lbl.as_ptr());
            }
        }
        let dev_menu_lbl = to_wide("Quellgerät (iCUE)");
        AppendMenuW(menu, MF_POPUP, dev_submenu as usize, dev_menu_lbl.as_ptr());
    }

    // Brightness submenu
    let bright_submenu = CreatePopupMenu();
    if !bright_submenu.is_null() {
        let bright_flag = |b: u8| -> u32 {
            MF_STRING | if brightness == b { MF_CHECKED } else { 0 }
        };
        for (pct, cmd, label) in [
            (100u8, CMD_BRIGHT_100, "100 %"),
            (75, CMD_BRIGHT_75, "75 %"),
            (50, CMD_BRIGHT_50, "50 %"),
            (25, CMD_BRIGHT_25, "25 %"),
        ] {
            let lbl = to_wide(label);
            AppendMenuW(bright_submenu, bright_flag(pct), cmd, lbl.as_ptr());
        }
        let bright_menu_lbl = to_wide("Helligkeit");
        AppendMenuW(menu, MF_POPUP, bright_submenu as usize, bright_menu_lbl.as_ptr());
    }

    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    // RAM grouped submenu
    let ram_submenu = CreatePopupMenu();
    if !ram_submenu.is_null() {
        let ram_flag = MF_STRING | if sync_ram { MF_CHECKED } else { 0 };
        let ram_lbl = to_wide("Sync aktiv");
        AppendMenuW(ram_submenu, ram_flag, CMD_TOGGLE_RAM, ram_lbl.as_ptr());

        let dimm_sync_flag = MF_STRING | if ram_sync_dimms { MF_CHECKED } else { 0 };
        let dimm_sync_lbl = to_wide("DIMMs synchron (gleiches Muster)");
        AppendMenuW(
            ram_submenu,
            dimm_sync_flag,
            CMD_TOGGLE_RAM_SYNC_DIMMS,
            dimm_sync_lbl.as_ptr(),
        );
        let resync_lbl = to_wide("DIMMs jetzt synchronisieren");
        AppendMenuW(
            ram_submenu,
            MF_STRING,
            CMD_RAM_RESYNC_DIMMS,
            resync_lbl.as_ptr(),
        );
        AppendMenuW(ram_submenu, MF_SEPARATOR, 0, ptr::null());

        let map_hdr = to_wide("Mapping-Modus");
        AppendMenuW(ram_submenu, MF_STRING | MF_GRAYED | MF_DISABLED, 0, map_hdr.as_ptr());
        let mode_flag = |m: MappingMode| -> u32 {
            MF_STRING | if mode == m { MF_CHECKED } else { 0 }
        };
        for (m, cmd, text) in [
            (MappingMode::Gradient, CMD_MODE_GRADIENT, "Gradient"),
            (MappingMode::Average, CMD_MODE_AVERAGE, "Durchschnitt"),
            (MappingMode::Mirror, CMD_MODE_MIRROR, "Mirror (1:1)"),
            (
                MappingMode::RainbowBar,
                CMD_MODE_RAINBOW_BAR,
                "Regenbogen-Laufleiste",
            ),
        ] {
            let lbl = to_wide(text);
            AppendMenuW(ram_submenu, mode_flag(m), cmd, lbl.as_ptr());
        }

        AppendMenuW(ram_submenu, MF_SEPARATOR, 0, ptr::null());
        let ram_fps_submenu = CreatePopupMenu();
        if !ram_fps_submenu.is_null() {
            for (cmd, fps_val, text) in [
                (CMD_RAM_FPS_20, 20u32, "20 FPS (Ultra-Effizient)"),
                (CMD_RAM_FPS_24, 24, "24 FPS (Sehr effizient)"),
                (CMD_RAM_FPS_32, 32, "32 FPS (Effizient – Standard)"),
                (CMD_RAM_FPS_40, 40, "40 FPS (Ausgewogen)"),
                (CMD_RAM_FPS_50, 50, "50 FPS (Maximal)"),
            ] {
                let flag = MF_STRING | if ram_rainbow_fps == fps_val { MF_CHECKED } else { 0 };
                let lbl = to_wide(text);
                AppendMenuW(ram_fps_submenu, flag, cmd, lbl.as_ptr());
            }
            let ram_fps_lbl = to_wide("Laufleisten-FPS");
            AppendMenuW(
                ram_submenu,
                MF_POPUP,
                ram_fps_submenu as usize,
                ram_fps_lbl.as_ptr(),
            );
        }

        let hw_resync_submenu = CreatePopupMenu();
        if !hw_resync_submenu.is_null() {
            for (cmd, secs_val, text) in [
                (CMD_RAM_HW_RESYNC_OFF, 0u32, "Aus"),
                (CMD_RAM_HW_RESYNC_10, 10, "Alle 10 s"),
                (CMD_RAM_HW_RESYNC_15, 15, "Alle 15 s (Standard)"),
                (CMD_RAM_HW_RESYNC_30, 30, "Alle 30 s"),
                (CMD_RAM_HW_RESYNC_60, 60, "Alle 60 s"),
            ] {
                let flag = MF_STRING | if ram_hw_resync_secs == secs_val { MF_CHECKED } else { 0 };
                let lbl = to_wide(text);
                AppendMenuW(hw_resync_submenu, flag, cmd, lbl.as_ptr());
            }
            let hw_resync_lbl = to_wide("Hardware Auto-Resync");
            AppendMenuW(
                ram_submenu,
                MF_POPUP,
                hw_resync_submenu as usize,
                hw_resync_lbl.as_ptr(),
            );
        }

        let ram_menu_lbl = to_wide("RAM (Trident Z5)");
        AppendMenuW(menu, MF_POPUP, ram_submenu as usize, ram_menu_lbl.as_ptr());
    }

    // GPU grouped submenu
    if let Some(name) = &gpu_name {
        let gpu_submenu = CreatePopupMenu();
        if !gpu_submenu.is_null() {
            let gpu_flag = MF_STRING | if sync_gpu { MF_CHECKED } else { 0 };
            let gpu_toggle_lbl = to_wide("Sync aktiv");
            AppendMenuW(gpu_submenu, gpu_flag, CMD_TOGGLE_GPU, gpu_toggle_lbl.as_ptr());
            AppendMenuW(gpu_submenu, MF_SEPARATOR, 0, ptr::null());

            let gpu_mode_submenu = CreatePopupMenu();
            if !gpu_mode_submenu.is_null() {
                let modes_list: [(usize, GpuSyncMode, &str); 4] = [
                    (
                        CMD_GPU_MODE_AUTO,
                        GpuSyncMode::Auto,
                        "Auto (Rainbow-Hardware + Live)",
                    ),
                    (
                        CMD_GPU_MODE_HW_RAINBOW,
                        GpuSyncMode::HardwareRainbow,
                        "Hardware-Rainbow (flüssig)",
                    ),
                    (
                        CMD_GPU_MODE_HW_MAGIC,
                        GpuSyncMode::HardwareMagic,
                        "Hardware-ColorCycle (Magic)",
                    ),
                    (
                        CMD_GPU_MODE_LIVE,
                        GpuSyncMode::Live,
                        "Live-Sync (Static)",
                    ),
                ];
                for (cmd, m, text) in modes_list {
                    let flag = MF_STRING | if gpu_mode == m { MF_CHECKED } else { 0 };
                    let lbl = to_wide(text);
                    AppendMenuW(gpu_mode_submenu, flag, cmd, lbl.as_ptr());
                }
                let mode_menu_lbl = to_wide("Modus");
                AppendMenuW(
                    gpu_submenu,
                    MF_POPUP,
                    gpu_mode_submenu as usize,
                    mode_menu_lbl.as_ptr(),
                );
            }

            let gpu_speed_submenu = CreatePopupMenu();
            if !gpu_speed_submenu.is_null() {
                let speeds: [(usize, GpuSpeedSetting, &str); 4] = [
                    (CMD_GPU_SPEED_AUTO, GpuSpeedSetting::Auto, "Auto (aus iCUE)"),
                    (CMD_GPU_SPEED_SLOW, GpuSpeedSetting::Slow, "Langsam"),
                    (CMD_GPU_SPEED_MID, GpuSpeedSetting::Mid, "Mittel"),
                    (CMD_GPU_SPEED_FAST, GpuSpeedSetting::Fast, "Schnell"),
                ];
                for (cmd, sp, text) in speeds {
                    let flag = MF_STRING | if gpu_speed == sp { MF_CHECKED } else { 0 };
                    let lbl = to_wide(text);
                    AppendMenuW(gpu_speed_submenu, flag, cmd, lbl.as_ptr());
                }
                let speed_menu_lbl = to_wide("Effekt-Tempo");
                AppendMenuW(
                    gpu_submenu,
                    MF_POPUP,
                    gpu_speed_submenu as usize,
                    speed_menu_lbl.as_ptr(),
                );
            }

            let gpu_rate_submenu = CreatePopupMenu();
            if !gpu_rate_submenu.is_null() {
                let rates: [(usize, u32, &str); 6] = [
                    (CMD_GPU_FPS_5, 5, "5 Hz (200 ms – sicher)"),
                    (CMD_GPU_FPS_7, 7, "7 Hz (143 ms – Standard)"),
                    (CMD_GPU_FPS_8, 8, "8 Hz (125 ms)"),
                    (CMD_GPU_FPS_10, 10, "10 Hz (100 ms)"),
                    (CMD_GPU_FPS_12, 12, "12 Hz (83 ms)"),
                    (CMD_GPU_FPS_15, 15, "15 Hz (67 ms – synchron)"),
                ];
                for (cmd, hz, text) in rates {
                    let flag = MF_STRING | if gpu_fps == hz { MF_CHECKED } else { 0 };
                    let lbl = to_wide(text);
                    AppendMenuW(gpu_rate_submenu, flag, cmd, lbl.as_ptr());
                }
                let rate_menu_lbl = to_wide("Live-Rate (Hz)");
                AppendMenuW(
                    gpu_submenu,
                    MF_POPUP,
                    gpu_rate_submenu as usize,
                    rate_menu_lbl.as_ptr(),
                );
            }

            AppendMenuW(gpu_submenu, MF_SEPARATOR, 0, ptr::null());
            let save_off_lbl = to_wide("Standard (Flash): Aus speichern");
            AppendMenuW(gpu_submenu, MF_STRING, CMD_GPU_SAVE_OFF, save_off_lbl.as_ptr());

            let gpu_menu_lbl = to_wide(&format!("GPU ({name})"));
            AppendMenuW(menu, MF_POPUP, gpu_submenu as usize, gpu_menu_lbl.as_ptr());
        }
    } else {
        let gpu_none_lbl = to_wide("GPU (nicht erkannt)");
        AppendMenuW(menu, MF_STRING | MF_GRAYED | MF_DISABLED, 0, gpu_none_lbl.as_ptr());
    }

    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    // Settings grouped submenu
    let settings_submenu = CreatePopupMenu();
    if !settings_submenu.is_null() {
        let autostart_flag = MF_STRING | if autostart::is_autostart_enabled() { MF_CHECKED } else { 0 };
        let autostart_lbl = to_wide("Mit Windows starten (Autostart)");
        AppendMenuW(settings_submenu, autostart_flag, CMD_TOGGLE_AUTOSTART, autostart_lbl.as_ptr());

        let off_flag = MF_STRING | if off_when_disabled { MF_CHECKED } else { 0 };
        let off_lbl = to_wide("Bei deaktiviertem Sync: LEDs aus");
        AppendMenuW(settings_submenu, off_flag, CMD_TOGGLE_OFF_WHEN_DISABLED, off_lbl.as_ptr());

        let game_flag = MF_STRING | if game_mode_hw_rainbow { MF_CHECKED } else { 0 };
        let game_lbl = to_wide("Game-Modus: Hardware-Rainbow im Vollbild");
        AppendMenuW(settings_submenu, game_flag, CMD_TOGGLE_GAME_MODE, game_lbl.as_ptr());

        let settings_menu_lbl = to_wide("Einstellungen");
        AppendMenuW(menu, MF_POPUP, settings_submenu as usize, settings_menu_lbl.as_ptr());
    }

    AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());

    let quit_label = to_wide("Beenden");
    AppendMenuW(menu, MF_STRING, CMD_QUIT, quit_label.as_ptr());

    let mut pt = Point { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    SetForegroundWindow(hwnd);
    TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
        pt.x,
        pt.y,
        0,
        hwnd,
        ptr::null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);
}

/// Runs the blocking Win32 tray message loop on the current thread until the user selects Quit.
pub fn run_tray_loop(shared: Arc<SharedSyncState>) -> Result<(), String> {
    unsafe {
        let h_instance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("iCueSyncConnectorTrayClass");
        let (icon_lg, icon_sm, owns_icon) = load_app_icons(h_instance);

        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance,
            h_icon: icon_lg,
            h_cursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbr_background: ptr::null_mut(),
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: icon_sm,
        };
        RegisterClassExW(&wc);

        let win_title = to_wide("iCue Sync Connector");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            win_title.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            h_instance,
            ptr::null_mut(),
        );
        if hwnd.is_null() {
            if owns_icon {
                DestroyIcon(icon_lg);
                if icon_sm != icon_lg {
                    DestroyIcon(icon_sm);
                }
            }
            return Err("Konnte verstecktes Tray-Fenster nicht erstellen".to_string());
        }

        let raw_shared = Arc::into_raw(shared.clone());
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_shared as isize);

        let mut nid = NotifyIconDataW {
            cb_size: std::mem::size_of::<NotifyIconDataW>() as u32,
            h_wnd: hwnd,
            u_id: 1,
            u_flags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            u_callback_message: WM_TRAYICON,
            h_icon: icon_sm,
            sz_tip: [0; 128],
            dw_state: 0,
            dw_state_mask: 0,
            sz_info: [0; 256],
            u_timeout_or_version: 0,
            sz_info_title: [0; 64],
            dw_info_flags: 0,
            guid_item: [0; 16],
            h_balloon_icon: ptr::null_mut(),
        };
        let tip = format!("iCue Sync Connector v{}", env!("CARGO_PKG_VERSION"));
        for (dst, ch) in nid.sz_tip.iter_mut().zip(tip.encode_utf16()) {
            *dst = ch;
        }
        Shell_NotifyIconW(NIM_ADD, &nid);

        type RegPowerNotifFn =
            unsafe extern "system" fn(HWND, *const [u8; 16], u32) -> *mut c_void;
        type UnregPowerNotifFn = unsafe extern "system" fn(*mut c_void) -> i32;
        type WtsRegSessionFn = unsafe extern "system" fn(HWND, u32) -> i32;
        type WtsUnregSessionFn = unsafe extern "system" fn(HWND) -> i32;

        let u32_mod = GetModuleHandleA(b"user32.dll\0".as_ptr() as *const c_char);
        let power_notif_handle = if !u32_mod.is_null() {
            let sym = GetProcAddress(
                u32_mod,
                b"RegisterPowerSettingNotification\0".as_ptr() as *const c_char,
            );
            if !sym.is_null() {
                let reg_fn: RegPowerNotifFn = std::mem::transmute(sym);
                reg_fn(
                    hwnd,
                    &GUID_CONSOLE_DISPLAY_STATE,
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            } else {
                ptr::null_mut()
            }
        } else {
            ptr::null_mut()
        };

        let wts_mod = LoadLibraryA(b"wtsapi32.dll\0".as_ptr() as *const c_char);
        let wts_registered = if !wts_mod.is_null() {
            let sym = GetProcAddress(
                wts_mod,
                b"WTSRegisterSessionNotification\0".as_ptr() as *const c_char,
            );
            if !sym.is_null() {
                let reg_fn: WtsRegSessionFn = std::mem::transmute(sym);
                reg_fn(hwnd, NOTIFY_FOR_THIS_SESSION) != 0
            } else {
                false
            }
        } else {
            false
        };

        let mut msg = Msg {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if !shared.running.load(Ordering::Relaxed) {
                break;
            }
        }

        if wts_registered && !wts_mod.is_null() {
            let sym = GetProcAddress(
                wts_mod,
                b"WTSUnRegisterSessionNotification\0".as_ptr() as *const c_char,
            );
            if !sym.is_null() {
                let unreg_fn: WtsUnregSessionFn = std::mem::transmute(sym);
                let _ = unreg_fn(hwnd);
            }
        }
        if !wts_mod.is_null() {
            FreeLibrary(wts_mod);
        }
        if !power_notif_handle.is_null() && !u32_mod.is_null() {
            let sym = GetProcAddress(
                u32_mod,
                b"UnregisterPowerSettingNotification\0".as_ptr() as *const c_char,
            );
            if !sym.is_null() {
                let unreg_fn: UnregPowerNotifFn = std::mem::transmute(sym);
                let _ = unreg_fn(power_notif_handle);
            }
        }

        Shell_NotifyIconW(NIM_DELETE, &nid);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Arc::from_raw(raw_shared));
        if owns_icon {
            DestroyIcon(icon_lg);
            if icon_sm != icon_lg {
                DestroyIcon(icon_sm);
            }
        }
    }
    Ok(())
}
