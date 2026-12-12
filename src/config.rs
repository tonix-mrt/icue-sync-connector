use crate::autostart;
use crate::mapper::MappingMode;
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

fn default_gpu_fps() -> u32 {
    7
}

fn default_ram_rainbow_fps() -> u32 {
    32
}

fn default_ram_hw_resync_secs() -> u32 {
    15
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GpuSyncMode {
    #[default]
    Auto,
    HardwareRainbow,
    HardwareMagic,
    Live,
}

impl GpuSyncMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Rainbow-HW + Live)",
            Self::HardwareRainbow => "Hardware-Rainbow",
            Self::HardwareMagic => "Hardware-ColorCycle",
            Self::Live => "Live-Sync (Static)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum, Default)]
#[serde(rename_all = "kebab-case")]
pub enum GpuSpeedSetting {
    #[default]
    Auto,
    Slow,
    Mid,
    Fast,
}

impl GpuSpeedSetting {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Slow => "Langsam",
            Self::Mid => "Mittel",
            Self::Fast => "Schnell",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct BridgeConfig {
    /// Substring filter for the Corsair iCUE source device model (e.g. "Commander" or "K70").
    pub device: Option<String>,
    /// Mapping strategy from Corsair LEDs to Trident Z5 LEDs.
    pub mode: MappingMode,
    /// Target sync refresh rate in frames per second (1..=60).
    pub fps: u32,
    /// Target refresh rate for synced RAM `RainbowBar` in frames per second (15..=60, default 32).
    #[serde(default = "default_ram_rainbow_fps")]
    pub ram_rainbow_fps: u32,
    /// Target refresh rate for MSI GPU NVAPI I2C commits in Hz (1..=30).
    #[serde(default = "default_gpu_fps")]
    pub gpu_fps: u32,
    /// MSI GPU lighting mode strategy (Auto uses onboard Rainbow during rainbow sweeps).
    #[serde(default)]
    pub gpu_mode: GpuSyncMode,
    /// MSI GPU onboard hardware effect speed.
    #[serde(default)]
    pub gpu_speed: GpuSpeedSetting,
    /// Global brightness percentage (0..=100).
    pub brightness: u8,
    /// Optional explicit ENE HAL effect ID override.
    pub effect_id: Option<u32>,
    /// Optional explicit path to `iCUESDK.x64_2019.dll`.
    pub sdk_dll: Option<PathBuf>,
    /// Enable syncing to G.SKILL Trident Z5 RAM.
    #[serde(default = "default_true")]
    pub sync_ram: bool,
    /// Keep left and right RAM DIMMs synchronized with the exact same pattern/phase.
    #[serde(default = "default_true")]
    pub ram_sync_dimms: bool,
    /// Periodic ENE hardware-rainbow resync interval in seconds (0 = disabled, default 15).
    #[serde(default = "default_ram_hw_resync_secs")]
    pub ram_hw_resync_secs: u32,
    /// Automatically switch RAM marquee to 0%-CPU hardware rainbow while a fullscreen app/game is active.
    #[serde(default = "default_true")]
    pub game_mode_hw_rainbow: bool,
    /// Enable syncing to MSI RTX GPU via NVAPI I2C.
    #[serde(default = "default_true")]
    pub sync_gpu: bool,
    /// Turn off target LEDs when sync is disabled, paused, disconnected, or exiting.
    #[serde(default = "default_true")]
    pub off_when_disabled: bool,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            device: None,
            mode: MappingMode::Gradient,
            fps: 15,
            ram_rainbow_fps: default_ram_rainbow_fps(),
            gpu_fps: default_gpu_fps(),
            gpu_mode: GpuSyncMode::Auto,
            gpu_speed: GpuSpeedSetting::Auto,
            brightness: 100,
            effect_id: None,
            sdk_dll: None,
            sync_ram: true,
            ram_sync_dimms: true,
            ram_hw_resync_secs: default_ram_hw_resync_secs(),
            game_mode_hw_rainbow: true,
            sync_gpu: true,
            off_when_disabled: true,
        }
    }
}

impl BridgeConfig {
    pub fn default_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let candidate = dir.join("config.toml");
                if candidate.exists() {
                    return candidate;
                }
            }
        }
        let installed = autostart::install_dir().join("config.toml");
        if installed.exists() {
            return installed;
        }
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                return dir.join("config.toml");
            }
        }
        PathBuf::from("config.toml")
    }

    pub fn load_or_default(path: &Path) -> Self {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(cfg) = toml::from_str::<BridgeConfig>(&text) {
                return cfg;
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let toml_str =
            toml::to_string_pretty(self).map_err(|e| format!("TOML-Serialisierung fehlgeschlagen: {e}"))?;
        fs::write(path, toml_str)
            .map_err(|e| format!("Konnte {} nicht schreiben: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let cfg = BridgeConfig {
            device: Some("Commander CORE XT".to_string()),
            mode: MappingMode::Mirror,
            fps: 20,
            ram_rainbow_fps: 40,
            gpu_fps: 8,
            gpu_mode: GpuSyncMode::HardwareRainbow,
            gpu_speed: GpuSpeedSetting::Fast,
            brightness: 75,
            effect_id: Some(0),
            sdk_dll: None,
            sync_ram: true,
            ram_sync_dimms: false,
            ram_hw_resync_secs: 30,
            game_mode_hw_rainbow: false,
            sync_gpu: false,
            off_when_disabled: false,
        };
        let s = toml::to_string_pretty(&cfg).unwrap();
        let parsed: BridgeConfig = toml::from_str(&s).unwrap();
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn legacy_config_defaults_targets_to_true() {
        let legacy = "mode = \"gradient\"\nfps = 15\nbrightness = 100\n";
        let parsed: BridgeConfig = toml::from_str(legacy).unwrap();
        assert!(parsed.sync_ram);
        assert!(parsed.ram_sync_dimms);
        assert_eq!(parsed.ram_hw_resync_secs, 15);
        assert!(parsed.game_mode_hw_rainbow);
        assert!(parsed.sync_gpu);
        assert!(parsed.off_when_disabled);
        assert_eq!(parsed.gpu_fps, 7);
        assert_eq!(parsed.ram_rainbow_fps, 32);
        assert_eq!(parsed.gpu_mode, GpuSyncMode::Auto);
        assert_eq!(parsed.gpu_speed, GpuSpeedSetting::Auto);
    }
}
