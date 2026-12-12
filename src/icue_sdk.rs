use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

type HMODULE = *mut c_void;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> HMODULE;
    fn GetProcAddress(h_module: HMODULE, lp_proc_name: *const c_char) -> *const c_void;
    fn FreeLibrary(h_lib_module: HMODULE) -> i32;
    fn GetLastError() -> u32;
}

struct DynamicLibrary {
    handle: HMODULE,
}

// Win32 HMODULE is process-global and thread-safe for GetProcAddress/FreeLibrary.
unsafe impl Send for DynamicLibrary {}
unsafe impl Sync for DynamicLibrary {}

impl DynamicLibrary {
    fn load(path: &Path) -> Result<Self, String> {
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("LoadLibraryW fehlgeschlagen (Win32 Error {err})"));
        }
        Ok(Self { handle })
    }

    unsafe fn get_symbol<T: Copy>(&self, name_nul: &[u8]) -> Result<T, String> {
        let sym = GetProcAddress(self.handle, name_nul.as_ptr() as *const c_char);
        if sym.is_null() {
            let err = GetLastError();
            let name = CStr::from_bytes_with_nul(name_nul)
                .map(|c| c.to_string_lossy())
                .unwrap_or_default();
            return Err(format!("Symbol {name} fehlt (Win32 Error {err})"));
        }
        Ok(std::mem::transmute_copy(&sym))
    }
}

impl Drop for DynamicLibrary {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                FreeLibrary(self.handle);
            }
        }
    }
}

pub const CORSAIR_STRING_SIZE_M: usize = 128;
pub const CORSAIR_DEVICE_COUNT_MAX: usize = 64;
pub const CORSAIR_DEVICE_LEDCOUNT_MAX: usize = 512;
pub const CDT_ALL: c_int = -1; // 0xFFFFFFFF

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorsairError {
    Success = 0,
    NotConnected = 1,
    NoControl = 2,
    IncompatibleProtocol = 3,
    InvalidArguments = 4,
    InvalidOperation = 5,
    DeviceNotFound = 6,
    NotAllowed = 7,
}

impl CorsairError {
    pub fn from_raw(v: c_int) -> Self {
        match v {
            0 => Self::Success,
            1 => Self::NotConnected,
            2 => Self::NoControl,
            3 => Self::IncompatibleProtocol,
            4 => Self::InvalidArguments,
            5 => Self::InvalidOperation,
            6 => Self::DeviceNotFound,
            7 => Self::NotAllowed,
            _ => Self::InvalidOperation,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Success => "CE_Success",
            Self::NotConnected => "CE_NotConnected (iCUE läuft nicht oder SDK/Software-Integrationen sind deaktiviert)",
            Self::NoControl => "CE_NoControl",
            Self::IncompatibleProtocol => "CE_IncompatibleProtocol",
            Self::InvalidArguments => "CE_InvalidArguments",
            Self::InvalidOperation => "CE_InvalidOperation",
            Self::DeviceNotFound => "CE_DeviceNotFound",
            Self::NotAllowed => "CE_NotAllowed",
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorsairSessionState {
    Invalid = 0,
    Closed = 1,
    Connecting = 2,
    Timeout = 3,
    ConnectionRefused = 4,
    ConnectionLost = 5,
    Connected = 6,
}

impl CorsairSessionState {
    pub fn from_raw(v: c_int) -> Self {
        match v {
            1 => Self::Closed,
            2 => Self::Connecting,
            3 => Self::Timeout,
            4 => Self::ConnectionRefused,
            5 => Self::ConnectionLost,
            6 => Self::Connected,
            _ => Self::Invalid,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Invalid => "Invalid",
            Self::Closed => "Closed",
            Self::Connecting => "Connecting",
            Self::Timeout => "Timeout (iCUE nicht gestartet oder antwortet nicht)",
            Self::ConnectionRefused => "ConnectionRefused (in iCUE 5: Einstellungen -> SDK -> Software-Integrationen aktivieren!)",
            Self::ConnectionLost => "ConnectionLost",
            Self::Connected => "Connected",
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CorsairVersion {
    pub major: c_int,
    pub minor: c_int,
    pub patch: c_int,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CorsairSessionDetails {
    pub client_version: CorsairVersion,
    pub server_version: CorsairVersion,
    pub server_host_version: CorsairVersion,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CorsairSessionStateChanged {
    pub state: c_int,
    pub details: CorsairSessionDetails,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CorsairDeviceFilter {
    pub device_type_mask: c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CorsairDeviceInfoRaw {
    pub device_type: c_int,
    pub id: [c_char; CORSAIR_STRING_SIZE_M],
    pub serial: [c_char; CORSAIR_STRING_SIZE_M],
    pub model: [c_char; CORSAIR_STRING_SIZE_M],
    pub led_count: c_int,
    pub channel_count: c_int,
}

impl Default for CorsairDeviceInfoRaw {
    fn default() -> Self {
        Self {
            device_type: 0,
            id: [0; CORSAIR_STRING_SIZE_M],
            serial: [0; CORSAIR_STRING_SIZE_M],
            model: [0; CORSAIR_STRING_SIZE_M],
            led_count: 0,
            channel_count: 0,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CorsairLedPosition {
    pub id: c_uint,
    pub cx: f64,
    pub cy: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CorsairLedColor {
    pub id: c_uint,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

type StateHandlerFn =
    unsafe extern "C" fn(context: *mut c_void, event_data: *const CorsairSessionStateChanged);
type CorsairConnectFn =
    unsafe extern "C" fn(on_state_changed: StateHandlerFn, context: *mut c_void) -> c_int;
type CorsairDisconnectFn = unsafe extern "C" fn() -> c_int;
type CorsairGetSessionDetailsFn = unsafe extern "C" fn(details: *mut CorsairSessionDetails) -> c_int;
type CorsairGetDevicesFn = unsafe extern "C" fn(
    filter: *const CorsairDeviceFilter,
    size_max: c_int,
    devices: *mut CorsairDeviceInfoRaw,
    size: *mut c_int,
) -> c_int;
type CorsairGetLedPositionsFn = unsafe extern "C" fn(
    device_id: *const c_char,
    size_max: c_int,
    led_positions: *mut CorsairLedPosition,
    size: *mut c_int,
) -> c_int;
type CorsairGetLedColorsFn = unsafe extern "C" fn(
    device_id: *const c_char,
    size: c_int,
    led_colors: *mut CorsairLedColor,
) -> c_int;

#[derive(Debug, Clone)]
pub struct IcueDevice {
    pub device_type: i32,
    pub id_raw: [c_char; CORSAIR_STRING_SIZE_M],
    pub id: String,
    #[allow(dead_code)]
    pub serial: String,
    pub model: String,
    pub led_count: usize,
    pub channel_count: usize,
}

impl IcueDevice {
    pub fn type_name(&self) -> &'static str {
        match self.device_type {
            0x0001 => "Keyboard",
            0x0002 => "Mouse",
            0x0004 => "Mousemat",
            0x0008 => "Headset",
            0x0010 => "HeadsetStand",
            0x0020 => "FanLedController",
            0x0040 => "LedController",
            0x0080 => "MemoryModule",
            0x0100 => "Cooler",
            0x0200 => "Motherboard",
            0x0400 => "GraphicsCard",
            0x0800 => "Touchbar",
            0x1000 => "GameController",
            _ => "Other",
        }
    }
}

struct SessionShared {
    mu: Mutex<(CorsairSessionState, CorsairSessionDetails)>,
    cv: Condvar,
}

unsafe extern "C" fn on_session_state_changed(
    context: *mut c_void,
    event_data: *const CorsairSessionStateChanged,
) {
    if context.is_null() || event_data.is_null() {
        return;
    }
    let shared = &*(context as *const SessionShared);
    let data = *event_data;
    if let Ok(mut guard) = shared.mu.lock() {
        guard.0 = CorsairSessionState::from_raw(data.state);
        guard.1 = data.details;
        shared.cv.notify_all();
    }
}

pub struct IcueClient {
    _lib: DynamicLibrary,
    fn_connect: CorsairConnectFn,
    fn_disconnect: CorsairDisconnectFn,
    fn_get_session_details: CorsairGetSessionDetailsFn,
    fn_get_devices: CorsairGetDevicesFn,
    fn_get_led_positions: CorsairGetLedPositionsFn,
    fn_get_led_colors: CorsairGetLedColorsFn,
    shared: Arc<SessionShared>,
    connected_called: bool,
}

impl IcueClient {
    pub fn load(explicit_dll: Option<&Path>) -> Result<Self, String> {
        let dll_path = resolve_sdk_dll(explicit_dll)?;
        let lib = DynamicLibrary::load(&dll_path).map_err(|e| {
            format!(
                "Konnte iCUESDK DLL nicht laden ({}): {}",
                dll_path.display(),
                e
            )
        })?;

        unsafe {
            let fn_connect: CorsairConnectFn = lib.get_symbol(b"CorsairConnect\0")?;
            let fn_disconnect: CorsairDisconnectFn = lib.get_symbol(b"CorsairDisconnect\0")?;
            let fn_get_session_details: CorsairGetSessionDetailsFn =
                lib.get_symbol(b"CorsairGetSessionDetails\0")?;
            let fn_get_devices: CorsairGetDevicesFn = lib.get_symbol(b"CorsairGetDevices\0")?;
            let fn_get_led_positions: CorsairGetLedPositionsFn =
                lib.get_symbol(b"CorsairGetLedPositions\0")?;
            let fn_get_led_colors: CorsairGetLedColorsFn =
                lib.get_symbol(b"CorsairGetLedColors\0")?;

            Ok(Self {
                _lib: lib,
                fn_connect,
                fn_disconnect,
                fn_get_session_details,
                fn_get_devices,
                fn_get_led_positions,
                fn_get_led_colors,
                shared: Arc::new(SessionShared {
                    mu: Mutex::new((CorsairSessionState::Closed, CorsairSessionDetails::default())),
                    cv: Condvar::new(),
                }),
                connected_called: false,
            })
        }
    }

    pub fn connect(&mut self, timeout: Duration) -> Result<(CorsairSessionState, CorsairSessionDetails), String> {
        if self.connected_called {
            unsafe { (self.fn_disconnect)() };
            self.connected_called = false;
        }
        {
            let mut g = self.shared.mu.lock().unwrap();
            g.0 = CorsairSessionState::Connecting;
        }

        let ctx = Arc::as_ptr(&self.shared) as *mut c_void;
        let err = CorsairError::from_raw(unsafe { (self.fn_connect)(on_session_state_changed, ctx) });
        if err != CorsairError::Success {
            return Err(format!("CorsairConnect fehlgeschlagen: {}", err.describe()));
        }
        self.connected_called = true;

        let deadline = Instant::now() + timeout;
        let mut guard = self.shared.mu.lock().unwrap();
        while matches!(
            guard.0,
            CorsairSessionState::Connecting | CorsairSessionState::Closed
        ) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (g, _) = self.shared.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = g;
        }

        let state = guard.0;
        let mut details = guard.1;
        drop(guard);

        unsafe {
            let mut live_details = CorsairSessionDetails::default();
            if CorsairError::from_raw((self.fn_get_session_details)(&mut live_details))
                == CorsairError::Success
            {
                details = live_details;
            }
        }
        Ok((state, details))
    }

    pub fn current_state(&self) -> CorsairSessionState {
        self.shared.mu.lock().map(|g| g.0).unwrap_or(CorsairSessionState::Invalid)
    }

    pub fn list_devices(&self) -> Result<Vec<IcueDevice>, String> {
        let filter = CorsairDeviceFilter {
            device_type_mask: CDT_ALL,
        };
        let mut raw = vec![CorsairDeviceInfoRaw::default(); CORSAIR_DEVICE_COUNT_MAX];
        let mut size: c_int = 0;
        let err = CorsairError::from_raw(unsafe {
            (self.fn_get_devices)(
                &filter,
                CORSAIR_DEVICE_COUNT_MAX as c_int,
                raw.as_mut_ptr(),
                &mut size,
            )
        });
        if err != CorsairError::Success {
            return Err(format!("CorsairGetDevices fehlgeschlagen: {}", err.describe()));
        }
        let count = (size.max(0) as usize).min(raw.len());
        Ok(raw[..count]
            .iter()
            .map(|r| IcueDevice {
                device_type: r.device_type,
                id_raw: r.id,
                id: c_buf_to_string(&r.id),
                serial: c_buf_to_string(&r.serial),
                model: c_buf_to_string(&r.model),
                led_count: r.led_count.max(0) as usize,
                channel_count: r.channel_count.max(0) as usize,
            })
            .collect())
    }

    /// Returns LED positions sorted spatially (left-to-right `cx`, then top-to-bottom `cy`).
    pub fn get_led_positions_sorted(&self, device: &IcueDevice) -> Result<Vec<CorsairLedPosition>, String> {
        let mut positions = vec![CorsairLedPosition::default(); CORSAIR_DEVICE_LEDCOUNT_MAX];
        let mut size: c_int = 0;
        let err = CorsairError::from_raw(unsafe {
            (self.fn_get_led_positions)(
                device.id_raw.as_ptr(),
                CORSAIR_DEVICE_LEDCOUNT_MAX as c_int,
                positions.as_mut_ptr(),
                &mut size,
            )
        });
        if err != CorsairError::Success {
            return Err(format!(
                "CorsairGetLedPositions({}) fehlgeschlagen: {}",
                device.model,
                err.describe()
            ));
        }
        let count = (size.max(0) as usize).min(positions.len());
        positions.truncate(count);
        positions.sort_by(|a, b| {
            a.cx.total_cmp(&b.cx)
                .then_with(|| a.cy.total_cmp(&b.cy))
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(positions)
    }

    pub fn get_led_colors(
        &self,
        device: &IcueDevice,
        led_ids: &[u32],
    ) -> Result<Vec<(u8, u8, u8)>, CorsairError> {
        if led_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut raw: Vec<CorsairLedColor> = led_ids
            .iter()
            .map(|&id| CorsairLedColor {
                id,
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            })
            .collect();
        let mut out = Vec::with_capacity(led_ids.len());
        self.get_led_colors_into(device, &mut raw, &mut out)?;
        Ok(out)
    }

    /// Reads current RGB LED colors into caller-owned reusable buffers (zero heap allocations).
    pub fn get_led_colors_into(
        &self,
        device: &IcueDevice,
        raw_buf: &mut [CorsairLedColor],
        out: &mut Vec<(u8, u8, u8)>,
    ) -> Result<(), CorsairError> {
        if raw_buf.is_empty() {
            out.clear();
            return Ok(());
        }
        let err = CorsairError::from_raw(unsafe {
            (self.fn_get_led_colors)(
                device.id_raw.as_ptr(),
                raw_buf.len() as c_int,
                raw_buf.as_mut_ptr(),
            )
        });
        if err != CorsairError::Success {
            return Err(err);
        }
        out.clear();
        out.extend(raw_buf.iter().map(|c| (c.r, c.g, c.b)));
        Ok(())
    }
}

impl Drop for IcueClient {
    fn drop(&mut self) {
        if self.connected_called {
            unsafe {
                (self.fn_disconnect)();
            }
            self.connected_called = false;
        }
    }
}

fn c_buf_to_string(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

pub fn resolve_sdk_dll(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("Angegebene iCUESDK DLL nicht gefunden: {}", p.display()));
    }

    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("iCUESDK.x64_2019.dll"));
            candidates.push(dir.join("sdk").join("iCUESDK.x64_2019.dll"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("iCUESDK.x64_2019.dll"));
        candidates.push(cwd.join("sdk").join("iCUESDK.x64_2019.dll"));
        candidates.push(
            cwd.join("sdk")
                .join("iCUESDK")
                .join("redist")
                .join("x64")
                .join("iCUESDK.x64_2019.dll"),
        );
    }
    let manifest_fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("sdk")
        .join("iCUESDK.x64_2019.dll");
    candidates.push(manifest_fallback);

    for c in &candidates {
        if c.exists() {
            return Ok(c.clone());
        }
    }

    Err(format!(
        "iCUESDK.x64_2019.dll nicht gefunden. Gesucht in: {}",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    #[test]
    fn sdk_v4_struct_layouts_match_c_abi() {
        assert_eq!(size_of::<CorsairDeviceFilter>(), 4);
        assert_eq!(size_of::<CorsairDeviceInfoRaw>(), 4 + 128 * 3 + 8);
        assert_eq!(size_of::<CorsairLedPosition>(), 24);
        assert_eq!(align_of::<CorsairLedPosition>(), 8);
        assert_eq!(size_of::<CorsairLedColor>(), 8);
        assert_eq!(size_of::<CorsairSessionDetails>(), 36);
        assert_eq!(size_of::<CorsairSessionStateChanged>(), 40);
    }
}
