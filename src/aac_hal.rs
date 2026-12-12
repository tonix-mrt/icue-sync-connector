use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Arc;

type HRESULT = i32;

const S_OK: HRESULT = 0;
const S_FALSE: HRESULT = 1;
const RPC_E_CHANGED_MODE: HRESULT = 0x8001_0106_u32 as i32;
const COINIT_APARTMENTTHREADED: u32 = 0x2;
const CLSCTX_INPROC_SERVER: u32 = 0x1;

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// CLSID {84D8717B-4E1F-4607-9C1A-14E1BDB7B675} -> ENE_DRAM_AIO.Hal (AacHal_x64.dll)
const CLSID_ENE_DRAM_AIO: Guid = Guid {
    data1: 0x84D8_717B,
    data2: 0x4E1F,
    data3: 0x4607,
    data4: [0x9C, 0x1A, 0x14, 0xE1, 0xBD, 0xB7, 0xB6, 0x75],
};

/// IID {F2C8D5B4-3854-4325-8A4F-FD7C5072E3B9} -> IAacLedDeviceHal
const IID_IAAC_LED_DEVICE_HAL: Guid = Guid {
    data1: 0xF2C8_D5B4,
    data2: 0x3854,
    data3: 0x4325,
    data4: [0x8A, 0x4F, 0xFD, 0x7C, 0x50, 0x72, 0xE3, 0xB9],
};

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> HRESULT;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HRESULT;
}

#[link(name = "oleaut32")]
extern "system" {
    fn SysStringLen(bstr: *const u16) -> u32;
    fn SysFreeString(bstr: *mut u16);
}

#[repr(C)]
struct IAacLedDeviceHalVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IAacLedDeviceHal, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut IAacLedDeviceHal) -> u32,
    release: unsafe extern "system" fn(*mut IAacLedDeviceHal) -> u32,
    enumerate:
        unsafe extern "system" fn(*mut IAacLedDeviceHal, *mut *mut IAacLedDevice, *mut u32) -> HRESULT,
}

#[repr(C)]
struct IAacLedDeviceHal {
    vtbl: *const IAacLedDeviceHalVtbl,
}

#[repr(C)]
struct IAacLedDeviceVtbl {
    query_interface:
        unsafe extern "system" fn(*mut IAacLedDevice, *const Guid, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut IAacLedDevice) -> u32,
    release: unsafe extern "system" fn(*mut IAacLedDevice) -> u32,
    get_capability: unsafe extern "system" fn(*mut IAacLedDevice, *mut *mut u16) -> HRESULT,
    set_effect:
        unsafe extern "system" fn(*mut IAacLedDevice, u32, *const u32, u32) -> HRESULT,
    synchronize: unsafe extern "system" fn(*mut IAacLedDevice, u32, u64) -> HRESULT,
    set_effect_opt_speed:
        unsafe extern "system" fn(*mut IAacLedDevice, u32, *const u32, u32, u32, u32) -> HRESULT,
    set_effect_opt_speed_brightness: unsafe extern "system" fn(
        *mut IAacLedDevice,
        u32,
        *const u32,
        u32,
        u32,
        u32,
        u32,
    ) -> HRESULT,
}

#[repr(C)]
struct IAacLedDevice {
    vtbl: *const IAacLedDeviceVtbl,
}

/// Packs 8-bit RGB into Windows COLORREF (`0x00BBGGRR`), matching `doSetEffect` in `AacHal_x64.dll`.
#[inline]
pub fn pack_colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupportedEffect {
    pub id: u32,
    pub name: String,
    pub customized_color: bool,
    pub synchronizable: bool,
    pub speed_supported: bool,
    pub direction_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCapability {
    pub device_name: String,
    pub led_count: usize,
    pub smb_device_address: Option<String>,
    pub supported_effects: Vec<SupportedEffect>,
    pub raw_xml: String,
}

impl DeviceCapability {
    /// Picks the best effect ID for per-LED direct RGB updates.
    pub fn pick_direct_effect_id(&self) -> u32 {
        // Prefer an explicit Manual / Direct / Static effect that supports customized_color.
        let priority_names = ["manual", "direct", "static_r", "static", "asus static", "adata_static"];
        for target in priority_names {
            if let Some(e) = self.supported_effects.iter().find(|e| {
                e.customized_color && e.name.trim().eq_ignore_ascii_case(target)
            }) {
                return e.id;
            }
        }
        // Next, prefer effect ID 0 or 0xFF or 1 with customized_color, or any customized_color effect.
        for preferred_id in [0u32, 0xFF, 1] {
            if let Some(e) = self
                .supported_effects
                .iter()
                .find(|e| e.customized_color && e.id == preferred_id)
            {
                return e.id;
            }
        }
        if let Some(e) = self.supported_effects.iter().find(|e| e.customized_color) {
            return e.id;
        }
        if let Some(e) = self.supported_effects.first() {
            return e.id;
        }
        0
    }

    /// Picks the native hardware Rainbow marquee/wave effect ID (e.g. ENE `Effect 0x05: Rainbow`).
    pub fn pick_rainbow_effect_id(&self) -> Option<u32> {
        let priority_names = ["rainbow", "msi_rainbowwave", "wave"];
        for target in priority_names {
            if let Some(e) = self
                .supported_effects
                .iter()
                .find(|e| e.name.trim().eq_ignore_ascii_case(target))
            {
                return Some(e.id);
            }
        }
        None
    }
}

struct ComSessionInner {
    should_uninit: bool,
    hal: NonNull<IAacLedDeviceHal>,
}

impl Drop for ComSessionInner {
    fn drop(&mut self) {
        unsafe {
            ((*self.hal.as_ptr()).vtbl.as_ref().unwrap().release)(self.hal.as_ptr());
            if self.should_uninit {
                CoUninitialize();
            }
        }
    }
}

pub struct ComSession {
    inner: Arc<ComSessionInner>,
}

impl ComSession {
    /// Initializes COM on the current thread and instantiates `ENE_DRAM_AIO.Hal`.
    pub fn new() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED) };
        let should_uninit = match hr {
            S_OK | S_FALSE => true,
            RPC_E_CHANGED_MODE => false,
            err => return Err(format!("CoInitializeEx failed: HRESULT 0x{:08X}", err as u32)),
        };

        let mut hal_raw: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_ENE_DRAM_AIO,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IAAC_LED_DEVICE_HAL,
                &mut hal_raw,
            )
        };
        if hr < 0 || hal_raw.is_null() {
            if should_uninit {
                unsafe { CoUninitialize() };
            }
            return Err(format!(
                "CoCreateInstance(ENE_DRAM_AIO.Hal) failed: HRESULT 0x{:08X} (is Trident Z Lighting Control / ENE_DRAM_AIO HAL installed?)",
                hr as u32
            ));
        }

        Ok(Self {
            inner: Arc::new(ComSessionInner {
                should_uninit,
                hal: NonNull::new(hal_raw as *mut IAacLedDeviceHal).unwrap(),
            }),
        })
    }

    /// Enumerates all ENE DRAM RGB devices controlled by `AacHal_x64.dll`.
    pub fn enumerate_devices(&self) -> Result<Vec<AacLedDevice>, String> {
        let hal_ptr = self.inner.hal.as_ptr();
        let mut count: u32 = 0;
        let hr = unsafe {
            ((*hal_ptr).vtbl.as_ref().unwrap().enumerate)(hal_ptr, ptr::null_mut(), &mut count)
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDeviceHal::Enumerate(count) failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut raw_ptrs: Vec<*mut IAacLedDevice> = vec![ptr::null_mut(); count as usize];
        let hr = unsafe {
            ((*hal_ptr).vtbl.as_ref().unwrap().enumerate)(
                hal_ptr,
                raw_ptrs.as_mut_ptr(),
                &mut count,
            )
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDeviceHal::Enumerate(list) failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        raw_ptrs.truncate(count as usize);

        let mut devices = Vec::with_capacity(raw_ptrs.len());
        for (idx, p) in raw_ptrs.into_iter().enumerate() {
            if let Some(ptr) = NonNull::new(p) {
                let mut dev = AacLedDevice {
                    index: idx,
                    ptr,
                    _session: self.inner.clone(),
                    capability: None,
                };
                if let Ok(cap) = dev.fetch_capability() {
                    dev.capability = Some(cap);
                }
                devices.push(dev);
            }
        }
        Ok(devices)
    }
}

pub struct AacLedDevice {
    pub index: usize,
    ptr: NonNull<IAacLedDevice>,
    _session: Arc<ComSessionInner>,
    pub capability: Option<DeviceCapability>,
}

impl AacLedDevice {
    pub fn fetch_capability(&self) -> Result<DeviceCapability, String> {
        let mut bstr: *mut u16 = ptr::null_mut();
        let hr = unsafe {
            ((*self.ptr.as_ptr()).vtbl.as_ref().unwrap().get_capability)(
                self.ptr.as_ptr(),
                &mut bstr,
            )
        };
        if hr < 0 || bstr.is_null() {
            return Err(format!(
                "IAacLedDevice::GetCapability failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        let xml = unsafe {
            let len = SysStringLen(bstr) as usize;
            let slice = std::slice::from_raw_parts(bstr, len);
            let s = String::from_utf16_lossy(slice);
            SysFreeString(bstr);
            s
        };
        Ok(parse_capability_xml(&xml, self.index))
    }

    pub fn led_count(&self) -> usize {
        self.capability
            .as_ref()
            .map(|c| c.led_count)
            .filter(|&n| n > 0)
            .unwrap_or(8)
    }

    pub fn name(&self) -> &str {
        self.capability
            .as_ref()
            .map(|c| c.device_name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("ENE DRAM RGB")
    }

    /// Sends RGB colors for each LED on this device using `IAacLedDevice::SetEffect`.
    pub fn set_colors(&self, effect_id: u32, rgb: &[(u8, u8, u8)]) -> Result<(), String> {
        let mut stack_buf = [0u32; 16];
        let heap_buf: Vec<u32>;
        let packed_ptr = if rgb.len() <= stack_buf.len() {
            for (dst, &(r, g, b)) in stack_buf.iter_mut().zip(rgb.iter()) {
                *dst = pack_colorref(r, g, b);
            }
            stack_buf.as_ptr()
        } else {
            heap_buf = rgb.iter().map(|&(r, g, b)| pack_colorref(r, g, b)).collect();
            heap_buf.as_ptr()
        };
        let hr = unsafe {
            ((*self.ptr.as_ptr()).vtbl.as_ref().unwrap().set_effect)(
                self.ptr.as_ptr(),
                effect_id,
                packed_ptr,
                rgb.len() as u32,
            )
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDevice::SetEffect(effect_id=0x{:X}, count={}) failed: HRESULT 0x{:08X}",
                effect_id,
                rgb.len(),
                hr as u32
            ));
        }
        Ok(())
    }

    /// Sends an effect with explicit speed and direction via `IAacLedDevice::SetEffectOptSpeed`.
    pub fn set_effect_opt_speed(
        &self,
        effect_id: u32,
        rgb: &[(u8, u8, u8)],
        speed: u32,
        direction: u32,
    ) -> Result<(), String> {
        let packed: Vec<u32> = rgb
            .iter()
            .map(|&(r, g, b)| pack_colorref(r, g, b))
            .collect();
        let hr = unsafe {
            ((*self.ptr.as_ptr())
                .vtbl
                .as_ref()
                .unwrap()
                .set_effect_opt_speed)(
                self.ptr.as_ptr(),
                effect_id,
                packed.as_ptr(),
                packed.len() as u32,
                speed,
                direction,
            )
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDevice::SetEffectOptSpeed(effect_id=0x{:X}, count={}) failed: HRESULT 0x{:08X}",
                effect_id,
                packed.len(),
                hr as u32
            ));
        }
        Ok(())
    }

    /// Synchronizes an onboard effect across multiple DIMMs via `IAacLedDevice::Synchronize`.
    pub fn synchronize(&self, effect_id: u32, tick_count: u64) -> Result<(), String> {
        let hr = unsafe {
            ((*self.ptr.as_ptr()).vtbl.as_ref().unwrap().synchronize)(
                self.ptr.as_ptr(),
                effect_id,
                tick_count,
            )
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDevice::Synchronize(effect_id=0x{:X}) failed: HRESULT 0x{:08X}",
                effect_id, hr as u32
            ));
        }
        Ok(())
    }

    /// Activates the onboard hardware Rainbow wave effect, falling back to `SetEffect` if needed.
    pub fn set_hardware_rainbow(
        &self,
        effect_id: u32,
        speed: u32,
        direction: u32,
    ) -> Result<(), String> {
        let dummy = vec![(0u8, 0u8, 0u8); self.led_count()];
        match self.set_effect_opt_speed(effect_id, &dummy, speed, direction) {
            Ok(()) => Ok(()),
            Err(_) => self.set_colors(effect_id, &dummy),
        }
    }

    /// Sends RGB colors with explicit speed/direction/brightness if supported by the effect.
    #[allow(dead_code)]
    pub fn set_colors_with_brightness(
        &self,
        effect_id: u32,
        rgb: &[(u8, u8, u8)],
        speed: u32,
        direction: u32,
        brightness: u32,
    ) -> Result<(), String> {
        let packed: Vec<u32> = rgb
            .iter()
            .map(|&(r, g, b)| pack_colorref(r, g, b))
            .collect();
        let hr = unsafe {
            ((*self.ptr.as_ptr())
                .vtbl
                .as_ref()
                .unwrap()
                .set_effect_opt_speed_brightness)(
                self.ptr.as_ptr(),
                effect_id,
                packed.as_ptr(),
                packed.len() as u32,
                speed,
                direction,
                brightness,
            )
        };
        if hr < 0 {
            return Err(format!(
                "IAacLedDevice::SetEffectOptSpeedBrightness failed: HRESULT 0x{:08X}",
                hr as u32
            ));
        }
        Ok(())
    }
}

impl Drop for AacLedDevice {
    fn drop(&mut self) {
        unsafe {
            ((*self.ptr.as_ptr()).vtbl.as_ref().unwrap().release)(self.ptr.as_ptr());
        }
    }
}

fn extract_tag_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim())
}

fn parse_bool_flag(s: Option<&str>) -> bool {
    matches!(
        s.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("true") | Some("yes")
    )
}

fn parse_effect_id(s: &str) -> Option<u32> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        t.parse::<u32>().ok()
    }
}

/// Parses the XML returned by `IAacLedDevice::GetCapability`.
pub fn parse_capability_xml(xml: &str, fallback_index: usize) -> DeviceCapability {
    let device_section = extract_tag_text(xml, "device").unwrap_or(xml);
    let device_head = device_section
        .split("<supported_effect>")
        .next()
        .unwrap_or(device_section);

    let device_name = extract_tag_text(device_head, "name")
        .or_else(|| extract_tag_text(device_head, "device_name"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("ENE DRAM #{}", fallback_index + 1));

    let led_count = extract_tag_text(device_head, "led_count")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let smb_device_address = extract_tag_text(device_head, "smb_device_address").map(str::to_string);

    let mut supported_effects = Vec::new();
    let effects_container = extract_tag_text(device_section, "supported_effect").unwrap_or("");
    let (item_open, item_close, mut cursor) = if effects_container.contains("<effect>") {
        ("<effect>", "</effect>", effects_container)
    } else {
        ("<supported_effect>", "</supported_effect>", device_section)
    };

    while let Some(start) = cursor.find(item_open) {
        let after_start = &cursor[start + item_open.len()..];
        let Some(end) = after_start.find(item_close) else {
            break;
        };
        let block = &after_start[..end];
        let id = extract_tag_text(block, "id")
            .or_else(|| extract_tag_text(block, "effect_id"))
            .and_then(parse_effect_id)
            .unwrap_or(0);
        let name = extract_tag_text(block, "name")
            .or_else(|| extract_tag_text(block, "effect_name"))
            .unwrap_or("Unknown")
            .to_string();
        let customized_color = parse_bool_flag(extract_tag_text(block, "customized_color"));
        let synchronizable = parse_bool_flag(extract_tag_text(block, "synchronizable"));
        // Note: speed_supported/direction_supported may contain nested <levels>/<default>.
        let speed_supported = parse_bool_flag(
            extract_tag_text(block, "speed_supported")
                .and_then(|s| s.split('<').next())
                .map(str::trim),
        );
        let direction_supported = parse_bool_flag(
            extract_tag_text(block, "direction_supported")
                .or_else(|| extract_tag_text(block, "tdirection_supported"))
                .and_then(|s| s.split('<').next())
                .map(str::trim),
        );

        supported_effects.push(SupportedEffect {
            id,
            name,
            customized_color,
            synchronizable,
            speed_supported,
            direction_supported,
        });
        cursor = &after_start[end + item_close.len()..];
    }

    DeviceCapability {
        device_name,
        led_count,
        smb_device_address,
        supported_effects,
        raw_xml: xml.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_colorref_matches_bgr_order() {
        assert_eq!(pack_colorref(0x11, 0x22, 0x33), 0x0033_2211);
        assert_eq!(pack_colorref(255, 0, 0), 0x0000_00FF);
        assert_eq!(pack_colorref(0, 255, 0), 0x0000_FF00);
        assert_eq!(pack_colorref(0, 0, 255), 0x00FF_0000);
    }

    #[test]
    fn parse_capability_xml_extracts_effects_and_leds() {
        let sample = r#"
        <?xml version="1.0" encoding="UTF-8"?>
        <root>
          <device>
            <name>ENE_RGB_AURA_6_0</name>
            <layout>
              <led_count>8</led_count>
              <led_name><led>Location_Mem_0</led></led_name>
              <smb_device_address>226</smb_device_address>
            </layout>
            <supported_effect>
              <effect><name>Manual</name><id>0</id><synchronizable>0</synchronizable><customized_color>1</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
              <effect><name>Static</name><id>1</id><synchronizable>0</synchronizable><customized_color>1</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
              <effect><name>Breathing</name><id>2</id><synchronizable>1</synchronizable><customized_color>1</customized_color><speed_supported>1<levels>255</levels></speed_supported><direction_supported>0</direction_supported></effect>
              <effect><name>Default</name><id>255</id><synchronizable>1</synchronizable><customized_color>0</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
            </supported_effect>
          </device>
        </root>
        "#;
        let cap = parse_capability_xml(sample, 0);
        assert_eq!(cap.device_name, "ENE_RGB_AURA_6_0");
        assert_eq!(cap.led_count, 8);
        assert_eq!(cap.smb_device_address.as_deref(), Some("226"));
        assert_eq!(cap.supported_effects.len(), 4);
        assert!(cap.supported_effects[2].speed_supported);
        assert_eq!(cap.pick_direct_effect_id(), 0);
        assert_eq!(cap.pick_rainbow_effect_id(), None);
    }

    #[test]
    fn pick_rainbow_effect_id_finds_native_rainbow() {
        let with_rainbow = r#"
        <root><device><name>ENE_RGB_AURA_6_0</name><layout><led_count>8</led_count></layout>
        <supported_effect>
          <effect><name>Manual</name><id>0</id><synchronizable>0</synchronizable><customized_color>1</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
          <effect><name>Rainbow</name><id>5</id><synchronizable>1</synchronizable><customized_color>0</customized_color><speed_supported>1</speed_supported><direction_supported>1</direction_supported></effect>
          <effect><name>Wave</name><id>11</id><synchronizable>1</synchronizable><customized_color>0</customized_color><speed_supported>1</speed_supported><direction_supported>0</direction_supported></effect>
        </supported_effect></device></root>
        "#;
        let cap = parse_capability_xml(with_rainbow, 0);
        assert_eq!(cap.pick_rainbow_effect_id(), Some(5));

        let without_rainbow = r#"
        <root><device><name>Basic</name><layout><led_count>8</led_count></layout>
        <supported_effect>
          <effect><name>Manual</name><id>0</id><synchronizable>0</synchronizable><customized_color>1</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
          <effect><name>Static</name><id>1</id><synchronizable>0</synchronizable><customized_color>1</customized_color><speed_supported>0</speed_supported><direction_supported>0</direction_supported></effect>
        </supported_effect></device></root>
        "#;
        let cap_none = parse_capability_xml(without_rainbow, 0);
        assert_eq!(cap_none.pick_rainbow_effect_id(), None);
    }
}
