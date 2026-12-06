use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::size_of;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

type HMODULE = *mut c_void;
pub type NvPhysicalGpuHandle = *mut c_void;
type NvStatus = i32;

const NVAPI_MAX_PHYSICAL_GPUS: usize = 64;
const NVAPI_OK: NvStatus = 0;

// NVAPI QueryInterface IDs (verified against OpenRGB dependencies/NVFC/nvapi.cpp and MSI NDA_x64.dll)
const ID_NVAPI_INITIALIZE: u32 = 0x0150_E828;
const ID_NVAPI_UNLOAD: u32 = 0xD22B_DD7E;
const ID_NVAPI_ENUM_PHYSICAL_GPUS: u32 = 0xE5AC_921F;
const ID_NVAPI_GPU_GET_FULL_NAME: u32 = 0xCEEE_8E9F;
const ID_NVAPI_GPU_GET_PCI_IDENTIFIERS: u32 = 0x2DDF_B66E;
const ID_NVAPI_I2C_WRITE_EX: u32 = 0x283A_C65A;
const ID_NVAPI_I2C_READ_EX: u32 = 0x4D7B_0709;

pub const MSI_GPU_I2C_ADDR: u8 = 0x68;
const NVAPI_I2C_PORT_GPU_RGB: u8 = 1;
const NVAPI_I2C_SPEED_DEFAULT: u32 = 0;

// MSI V2 GPU (ITE IT8232) I2C registers
pub const REG_MODE: u8 = 0x22;
pub const REG_UNKNOWN: u8 = 0x2E;
pub const REG_R1: u8 = 0x30;
pub const REG_G1: u8 = 0x31;
pub const REG_B1: u8 = 0x32;
pub const REG_BRIGHTNESS: u8 = 0x36;
pub const REG_SPEED: u8 = 0x38;
pub const REG_SAVE: u8 = 0x3F;
pub const REG_CONTROL: u8 = 0x46;
pub const REG_FW_VER: u8 = 0xEC;
pub const REG_CHIP_ID: u8 = 0xED;

const CONTROL_DIR_RIGHT: u8 = 0x00;
const CONTROL_DIR_LEFT: u8 = 0x02;

const MODE_OFF: u8 = 0x01;
const MODE_MAGIC: u8 = 0x07;
const MODE_RAINBOW: u8 = 0x08;
const MODE_STATIC: u8 = 0x13;
const MODE_IDLE: u8 = 0x1C;
const WRITE_DELAY: Duration = Duration::from_millis(2);
const MODE_SWITCH_DELAY: Duration = Duration::from_millis(20);
const RETRY_DELAY: Duration = Duration::from_millis(25);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuHardwareEffect {
    Rainbow,
    Magic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuEffectSpeed {
    Slow,
    Mid,
    Fast,
}

impl GpuEffectSpeed {
    pub fn register_value(self) -> u8 {
        match self {
            Self::Slow => 0x04,
            Self::Mid => 0x02,
            Self::Fast => 0x01,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Slow => "Langsam",
            Self::Mid => "Mittel",
            Self::Fast => "Schnell",
        }
    }
}

/// Quantizes `0..=100` brightness to MSI IT8232 hardware effect steps (`0` or `20..=100`).
pub fn quantize_hw_brightness(brightness: u8) -> u8 {
    if brightness == 0 {
        0
    } else {
        let step = ((brightness.min(100) as u16 + 19) / 20).clamp(1, 5) as u8;
        step * 20
    }
}

const PCI_VENDOR_NVIDIA: u16 = 0x10DE;
const PCI_SUBSYS_VENDOR_MSI: u16 = 0x1462;

/// Known NVIDIA RTX 40/50-series PCI device IDs using the MSI V2 (IT8232) I2C controller at 0x68.
const MSI_V2_NVIDIA_DEV_IDS: &[u16] = &[
    0x2684, // RTX 4090
    0x2685, // RTX 4090 D
    0x2702, // RTX 4080 SUPER
    0x2704, // RTX 4080
    0x2705, // RTX 4070 Ti SUPER
    0x2782, // RTX 4070 Ti
    0x2783, // RTX 4070 SUPER
    0x2786, // RTX 4070
    0x2803, // RTX 4060 Ti
    0x2805, // RTX 4060 Ti 16GB
    0x2860, // RTX 4070 Max-Q / variant
    0x2882, // RTX 4060
    0x2B85, // RTX 5090
    0x2C02, // RTX 5080
    0x2C05, // RTX 5070 Ti
    0x2F04, // RTX 5070
];

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> HMODULE;
    fn GetProcAddress(h_module: HMODULE, lp_proc_name: *const c_char) -> *const c_void;
    fn FreeLibrary(h_lib_module: HMODULE) -> i32;
    fn GetLastError() -> u32;
}

type QueryInterfaceFn = unsafe extern "C" fn(id: u32) -> *const c_void;
type NvApiInitializeFn = unsafe extern "C" fn() -> NvStatus;
type NvApiUnloadFn = unsafe extern "C" fn() -> NvStatus;
type NvApiEnumPhysicalGpusFn =
    unsafe extern "C" fn(handles: *mut NvPhysicalGpuHandle, count: *mut c_int) -> NvStatus;
type NvApiGpuGetFullNameFn =
    unsafe extern "C" fn(handle: NvPhysicalGpuHandle, name: *mut c_char) -> NvStatus;
type NvApiGpuGetPciIdentifiersFn = unsafe extern "C" fn(
    handle: NvPhysicalGpuHandle,
    device_id: *mut u32,
    sub_system_id: *mut u32,
    revision_id: *mut u32,
    ext_device_id: *mut u32,
) -> NvStatus;
type NvApiI2cXferExFn = unsafe extern "C" fn(
    handle: NvPhysicalGpuHandle,
    i2c_info: *mut NvI2cInfoV3,
    unknown: *mut u32,
) -> NvStatus;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct NvI2cInfoV3 {
    pub version: u32,
    pub display_mask: u32,
    pub is_ddc_port: u8,
    pub i2c_dev_address: u8,
    pub i2c_reg_address: *mut u8,
    pub reg_addr_size: u32,
    pub data: *mut u8,
    pub size: u32,
    pub i2c_speed: u32,
    pub i2c_speed_khz: u32,
    pub port_id: u8,
    pub is_port_id_set: u32,
}

impl NvI2cInfoV3 {
    pub fn new(
        i2c_addr_7bit: u8,
        reg_ptr: *mut u8,
        data_ptr: *mut u8,
        data_size: u32,
    ) -> Self {
        Self {
            version: (3u32 << 16) | (size_of::<Self>() as u32),
            display_mask: 0,
            is_ddc_port: 0,
            i2c_dev_address: i2c_addr_7bit << 1,
            i2c_reg_address: reg_ptr,
            reg_addr_size: 1,
            data: data_ptr,
            size: data_size,
            i2c_speed: 0xFFFF,
            i2c_speed_khz: NVAPI_I2C_SPEED_DEFAULT,
            port_id: NVAPI_I2C_PORT_GPU_RGB,
            is_port_id_set: 1,
        }
    }
}

pub struct NvApiSession {
    lib: HMODULE,
    fn_unload: Option<NvApiUnloadFn>,
    fn_enum_gpus: NvApiEnumPhysicalGpusFn,
    fn_get_name: NvApiGpuGetFullNameFn,
    fn_get_pci: NvApiGpuGetPciIdentifiersFn,
    fn_i2c_write_ex: NvApiI2cXferExFn,
    fn_i2c_read_ex: NvApiI2cXferExFn,
}

unsafe impl Send for NvApiSession {}
unsafe impl Sync for NvApiSession {}

impl NvApiSession {
    pub fn new() -> Result<Arc<Self>, String> {
        let candidates = [
            Path::new(r"C:\Windows\System32\nvapi64.dll"),
            Path::new("nvapi64.dll"),
        ];
        let mut handle: HMODULE = ptr::null_mut();
        for p in &candidates {
            let wide: Vec<u16> = p
                .as_os_str()
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let h = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !h.is_null() {
                handle = h;
                break;
            }
        }
        if handle.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!("Konnte nvapi64.dll nicht laden (Win32 Error {err})"));
        }

        let qi_sym = unsafe {
            GetProcAddress(handle, b"nvapi_QueryInterface\0".as_ptr() as *const c_char)
        };
        if qi_sym.is_null() {
            unsafe { FreeLibrary(handle) };
            return Err("Symbol nvapi_QueryInterface fehlt in nvapi64.dll".to_string());
        }
        let qi: QueryInterfaceFn = unsafe { std::mem::transmute_copy(&qi_sym) };

        let query = |id: u32, name: &str| -> Result<*const c_void, String> {
            let p = unsafe { qi(id) };
            if p.is_null() {
                Err(format!("NVAPI-Funktion {name} (0x{id:08X}) nicht verfügbar"))
            } else {
                Ok(p)
            }
        };

        let init_ptr = match query(ID_NVAPI_INITIALIZE, "NvAPI_Initialize") {
            Ok(p) => p,
            Err(e) => {
                unsafe { FreeLibrary(handle) };
                return Err(e);
            }
        };
        let fn_init: NvApiInitializeFn = unsafe { std::mem::transmute_copy(&init_ptr) };
        let rc = unsafe { fn_init() };
        if rc != NVAPI_OK {
            unsafe { FreeLibrary(handle) };
            return Err(format!("NvAPI_Initialize fehlgeschlagen (NV_STATUS {rc})"));
        }

        let fn_unload: Option<NvApiUnloadFn> = unsafe {
            let p = qi(ID_NVAPI_UNLOAD);
            if p.is_null() {
                None
            } else {
                Some(std::mem::transmute_copy(&p))
            }
        };

        let res = (|| -> Result<Arc<Self>, String> {
            let enum_p = query(ID_NVAPI_ENUM_PHYSICAL_GPUS, "NvAPI_EnumPhysicalGPUs")?;
            let name_p = query(ID_NVAPI_GPU_GET_FULL_NAME, "NvAPI_GPU_GetFullName")?;
            let pci_p = query(ID_NVAPI_GPU_GET_PCI_IDENTIFIERS, "NvAPI_GPU_GetPCIIdentifiers")?;
            let w_p = query(ID_NVAPI_I2C_WRITE_EX, "NvAPI_I2CWriteEx")?;
            let r_p = query(ID_NVAPI_I2C_READ_EX, "NvAPI_I2CReadEx")?;
            unsafe {
                Ok(Arc::new(Self {
                    lib: handle,
                    fn_unload,
                    fn_enum_gpus: std::mem::transmute_copy(&enum_p),
                    fn_get_name: std::mem::transmute_copy(&name_p),
                    fn_get_pci: std::mem::transmute_copy(&pci_p),
                    fn_i2c_write_ex: std::mem::transmute_copy(&w_p),
                    fn_i2c_read_ex: std::mem::transmute_copy(&r_p),
                }))
            }
        })();

        if res.is_err() {
            if let Some(u) = fn_unload {
                unsafe { u() };
            }
            unsafe { FreeLibrary(handle) };
        }
        res
    }

    /// Enumerates all supported MSI V2 (IT8232) GPUs on this system.
    pub fn find_msi_v2_gpus(self: &Arc<Self>) -> Result<Vec<MsiGpuDevice>, String> {
        let mut handles: [NvPhysicalGpuHandle; NVAPI_MAX_PHYSICAL_GPUS] =
            [ptr::null_mut(); NVAPI_MAX_PHYSICAL_GPUS];
        let mut count: c_int = 0;
        let rc = unsafe { (self.fn_enum_gpus)(handles.as_mut_ptr(), &mut count) };
        if rc != NVAPI_OK {
            return Err(format!("NvAPI_EnumPhysicalGPUs fehlgeschlagen (NV_STATUS {rc})"));
        }

        let mut gpus = Vec::new();
        let n = (count.max(0) as usize).min(NVAPI_MAX_PHYSICAL_GPUS);
        for &h in &handles[..n] {
            if h.is_null() {
                continue;
            }
            let mut dev_id: u32 = 0;
            let mut subsys_id: u32 = 0;
            let mut rev_id: u32 = 0;
            let mut ext_dev_id: u32 = 0;
            let pci_rc = unsafe {
                (self.fn_get_pci)(h, &mut dev_id, &mut subsys_id, &mut rev_id, &mut ext_dev_id)
            };
            if pci_rc != NVAPI_OK {
                continue;
            }
            let vendor_id = (dev_id & 0xFFFF) as u16;
            let device_id = (dev_id >> 16) as u16;
            let subsys_vendor_id = (subsys_id & 0xFFFF) as u16;
            let subsys_device_id = (subsys_id >> 16) as u16;

            if !is_msi_v2_gpu(vendor_id, device_id, subsys_vendor_id, subsys_device_id) {
                continue;
            }

            let mut name_buf = [0 as c_char; 64];
            let name = unsafe {
                if (self.fn_get_name)(h, name_buf.as_mut_ptr()) == NVAPI_OK {
                    CStr::from_ptr(name_buf.as_ptr()).to_string_lossy().into_owned()
                } else {
                    format!("MSI NVIDIA GPU (0x{device_id:04X})")
                }
            };

            let mut dev = MsiGpuDevice {
                session: self.clone(),
                handle: h,
                name,
                vendor_id,
                device_id,
                subsys_vendor_id,
                subsys_device_id,
                i2c_addr: MSI_GPU_I2C_ADDR,
                chip_id: None,
                fw_version: None,
                static_initialized: AtomicBool::new(false),
            };
            dev.chip_id = dev.read_chip_id().ok();
            dev.fw_version = dev.read_fw_version().ok();
            gpus.push(dev);
        }
        Ok(gpus)
    }
}

impl Drop for NvApiSession {
    fn drop(&mut self) {
        if let Some(u) = self.fn_unload {
            unsafe {
                u();
            }
        }
        if !self.lib.is_null() {
            unsafe {
                FreeLibrary(self.lib);
            }
        }
    }
}

pub fn is_msi_v2_gpu(
    vendor_id: u16,
    device_id: u16,
    subsys_vendor_id: u16,
    _subsys_device_id: u16,
) -> bool {
    vendor_id == PCI_VENDOR_NVIDIA
        && subsys_vendor_id == PCI_SUBSYS_VENDOR_MSI
        && MSI_V2_NVIDIA_DEV_IDS.contains(&device_id)
}

pub struct MsiGpuDevice {
    session: Arc<NvApiSession>,
    handle: NvPhysicalGpuHandle,
    pub name: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub subsys_vendor_id: u16,
    pub subsys_device_id: u16,
    pub i2c_addr: u8,
    pub chip_id: Option<u16>,
    pub fw_version: Option<[u8; 4]>,
    static_initialized: AtomicBool,
}

unsafe impl Send for MsiGpuDevice {}
unsafe impl Sync for MsiGpuDevice {}

impl MsiGpuDevice {
    pub fn read_block(&self, reg: u8, len: usize) -> Result<Vec<u8>, String> {
        if len == 0 || len > 64 {
            return Err(format!("Ungültige I2C-Blocklänge: {len}"));
        }
        let mut reg_buf = reg;
        let mut buf = vec![0u8; len];
        let mut unknown = 0u32;
        let mut info =
            NvI2cInfoV3::new(self.i2c_addr, &mut reg_buf, buf.as_mut_ptr(), len as u32);
        let rc = unsafe { (self.session.fn_i2c_read_ex)(self.handle, &mut info, &mut unknown) };
        if rc != NVAPI_OK {
            return Err(format!(
                "NvAPI_I2CReadEx(addr=0x{:02X}, reg=0x{:02X}, len={len}) fehlgeschlagen (NV_STATUS {rc})",
                self.i2c_addr, reg
            ));
        }
        Ok(buf)
    }

    pub fn read_register(&self, reg: u8) -> Result<u8, String> {
        Ok(self.read_block(reg, 1)?[0])
    }

    pub fn read_chip_id(&self) -> Result<u16, String> {
        let bytes = self.read_block(REG_CHIP_ID, 2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    pub fn read_fw_version(&self) -> Result<[u8; 4], String> {
        let bytes = self.read_block(REG_FW_VER, 4)?;
        Ok([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    pub fn format_fw_version(&self) -> String {
        match self.fw_version {
            Some([a, b, c, d]) => format!("{a:02X}.{b:02X}.{c:02X}.{d:02X}"),
            None => "-".to_string(),
        }
    }

    pub fn write_register(&self, reg: u8, val: u8) -> Result<(), String> {
        self.write_register_delay(reg, val, WRITE_DELAY)
    }

    fn write_register_delay(&self, reg: u8, val: u8, delay: Duration) -> Result<(), String> {
        let mut last_rc = 0;
        for attempt in 0..2 {
            let mut reg_buf = reg;
            let mut val_buf = val;
            let mut unknown = 0u32;
            let mut info = NvI2cInfoV3::new(self.i2c_addr, &mut reg_buf, &mut val_buf, 1);
            let rc =
                unsafe { (self.session.fn_i2c_write_ex)(self.handle, &mut info, &mut unknown) };
            if rc == NVAPI_OK {
                thread::sleep(delay);
                return Ok(());
            }
            last_rc = rc;
            if attempt == 0 {
                thread::sleep(RETRY_DELAY);
            }
        }
        Err(format!(
            "NvAPI_I2CWriteEx(addr=0x{:02X}, reg=0x{:02X}, val=0x{:02X}) fehlgeschlagen (NV_STATUS {last_rc})",
            self.i2c_addr, reg, val
        ))
    }

    /// Switches the GPU IT8232 MCU into a native onboard hardware effect (runs smoothly without I2C traffic).
    pub fn set_hardware_effect(
        &self,
        effect: GpuHardwareEffect,
        speed: GpuEffectSpeed,
        brightness: u8,
        reverse_direction: bool,
    ) -> Result<(), String> {
        let hw_bright = quantize_hw_brightness(brightness);
        if hw_bright == 0 {
            return self.set_off();
        }
        self.static_initialized.store(false, Ordering::Relaxed);
        match effect {
            GpuHardwareEffect::Rainbow => {
                let dir = if reverse_direction {
                    CONTROL_DIR_LEFT
                } else {
                    CONTROL_DIR_RIGHT
                };
                self.write_register_delay(REG_CONTROL, dir, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_UNKNOWN, 0x00, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_MODE, MODE_IDLE, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_BRIGHTNESS, hw_bright, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_SPEED, speed.register_value(), MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_MODE, MODE_RAINBOW, MODE_SWITCH_DELAY)?;
            }
            GpuHardwareEffect::Magic => {
                self.write_register_delay(REG_UNKNOWN, 0x00, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_MODE, MODE_IDLE, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_CONTROL, CONTROL_DIR_RIGHT, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_BRIGHTNESS, hw_bright, MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_SPEED, speed.register_value(), MODE_SWITCH_DELAY)?;
                self.write_register_delay(REG_MODE, MODE_MAGIC, MODE_SWITCH_DELAY)?;
            }
        }
        Ok(())
    }

    /// Marks static mode as needing full register initialization on the next color write.
    pub fn reset_mode_state(&self) {
        self.static_initialized.store(false, Ordering::Relaxed);
    }

    /// Sets static RGB color on the MSI V2 GPU via IT8232 I2C registers (without flash save or MODE_IDLE dark flicker).
    pub fn set_color(&self, r: u8, g: u8, b: u8) -> Result<(), String> {
        if r == 0 && g == 0 && b == 0 {
            return self.set_off();
        }
        if !self.static_initialized.load(Ordering::Relaxed) {
            self.write_register(REG_UNKNOWN, 0x00)?;
            self.write_register(REG_BRIGHTNESS, 100)?;
        }
        self.write_register(REG_R1, r)?;
        self.write_register(REG_G1, g)?;
        self.write_register(REG_B1, b)?;
        self.write_register(REG_MODE, MODE_STATIC)?;
        self.static_initialized.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_off(&self) -> Result<(), String> {
        self.static_initialized.store(false, Ordering::Relaxed);
        self.write_register(REG_UNKNOWN, 0x00)?;
        self.write_register(REG_R1, 0)?;
        self.write_register(REG_G1, 0)?;
        self.write_register(REG_B1, 0)?;
        self.write_register(REG_MODE, MODE_OFF)?;
        Ok(())
    }

    /// Commits current lighting settings to GPU onboard flash (`REG_SAVE = 0x3F`). Only for explicit `set --save`.
    pub fn save_to_flash(&self) -> Result<(), String> {
        self.write_register(REG_SAVE, 0x00)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv_i2c_info_v3_layout_matches_msvc_x64() {
        assert_eq!(size_of::<NvI2cInfoV3>(), 64);
        let mut reg = 0xEDu8;
        let mut data = 0u8;
        let info = NvI2cInfoV3::new(0x68, &mut reg, &mut data, 1);
        assert_eq!(info.version, (3 << 16) | 64);
        assert_eq!(info.i2c_dev_address, 0xD0);
        assert_eq!(info.i2c_speed_khz, NVAPI_I2C_SPEED_DEFAULT);
        assert_eq!(info.port_id, 1);
        assert_eq!(info.is_port_id_set, 1);
    }

    #[test]
    fn detects_msi_rtx_4080_super_subsys_5111() {
        assert!(is_msi_v2_gpu(0x10DE, 0x2702, 0x1462, 0x5111));
        assert!(!is_msi_v2_gpu(0x10DE, 0x2702, 0x1043, 0x5111)); // ASUS subvendor
        assert!(!is_msi_v2_gpu(0x1002, 0x744C, 0x1462, 0x5111)); // AMD vendor
    }

    #[test]
    fn quantizes_hardware_brightness_and_maps_speed_registers() {
        assert_eq!(quantize_hw_brightness(0), 0);
        assert_eq!(quantize_hw_brightness(1), 20);
        assert_eq!(quantize_hw_brightness(25), 40);
        assert_eq!(quantize_hw_brightness(50), 60);
        assert_eq!(quantize_hw_brightness(75), 80);
        assert_eq!(quantize_hw_brightness(100), 100);

        assert_eq!(GpuEffectSpeed::Slow.register_value(), 0x04);
        assert_eq!(GpuEffectSpeed::Mid.register_value(), 0x02);
        assert_eq!(GpuEffectSpeed::Fast.register_value(), 0x01);
    }
}
