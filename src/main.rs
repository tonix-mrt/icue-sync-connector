use clap::{Parser, Subcommand, ValueEnum};
use icue_sync_connector::aac_hal::{AacLedDevice, ComSession};
use icue_sync_connector::autostart::{self, SingleInstanceGuard};
use icue_sync_connector::config::{BridgeConfig, GpuSpeedSetting, GpuSyncMode};
use icue_sync_connector::icue_sdk::{CorsairSessionState, IcueClient};
use icue_sync_connector::logging;
use icue_sync_connector::mapper::{map_colors, parse_hex_colors, MappingMode};
use icue_sync_connector::msi_gpu::NvApiSession;
use icue_sync_connector::sync_engine;
use icue_sync_connector::tray::{self, SharedSyncState};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

static CTRL_C_FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

#[link(name = "kernel32")]
extern "system" {
    fn SetConsoleCtrlHandler(
        handler_routine: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    if let Some(flag) = CTRL_C_FLAG.get() {
        flag.store(false, Ordering::Relaxed);
        return 1;
    }
    0
}

fn install_ctrlc_handler(shared: &Arc<SharedSyncState>) {
    let running = Arc::new(AtomicBool::new(true));
    let _ = CTRL_C_FLAG.set(running.clone());
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
    }
    let shared_clone = shared.clone();
    thread::spawn(move || {
        while running.load(Ordering::Relaxed) && shared_clone.running.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
        shared_clone.running.store(false, Ordering::Relaxed);
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SetTarget {
    All,
    Ram,
    Gpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum AutostartAction {
    On,
    Off,
    Status,
}

#[derive(Parser)]
#[command(
    name = "icue-sync-connector",
    version,
    about = "iCue Sync Connector – Synchronisiert Corsair iCUE 5 RGB-Farben auf G.SKILL Trident Z5 DDR5 RAM und MSI RTX GPUs"
)]
struct Cli {
    /// Pfad zu einer optionalen config.toml
    #[arg(long)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Liest Hardware-Informationen aus ENE DRAM HAL, MSI GPU (NVAPI I2C) und optional iCUE SDK
    Probe {
        /// Zusätzlich Verbindung zu iCUE 5 über iCUESDK testen und Corsair-Geräte auflisten
        #[arg(long)]
        icue: bool,
        /// Rohe GetCapability()-XML-Ausgabe pro RAM-Modul anzeigen
        #[arg(long)]
        raw_xml: bool,
        /// Optionaler Pfad zur iCUESDK.x64_2019.dll
        #[arg(long)]
        sdk_dll: Option<PathBuf>,
    },
    /// Setzt statisch eine Farbe oder einen Farbverlauf auf RAM und/oder MSI GPU (z. B. #FF00AA oder FF0000,0000FF)
    Set {
        /// Hex-Farbe (#RRGGBB) oder kommagetrennte Verlaufsliste (#FF0000,#0000FF)
        color: String,
        /// Zielgerät(e): all, ram oder gpu
        #[arg(long, value_enum, default_value_t = SetTarget::All)]
        target: SetTarget,
        /// Effekt-ID für RAM manuell überschreiben (Standard: automatisch aus Capability-XML)
        #[arg(long)]
        effect: Option<u32>,
        /// Nur ein bestimmtes RAM-DIMM (0-basiert) ansteuern
        #[arg(long)]
        dimm: Option<usize>,
        /// GPU-Farbe dauerhaft im GPU-Flash speichern (nur bei Bedarf nutzen)
        #[arg(long)]
        save: bool,
    },
    /// Startet die Live-Synchronisation von Corsair iCUE 5 auf Trident Z5 RAM und MSI GPU
    Sync {
        /// Teilstring des Corsair-Quellgeräts (z. B. "Commander" oder "K70"); Standard: Gerät mit meisten LEDs
        #[arg(long)]
        device: Option<String>,
        /// Zuordnungsmodus für RAM (gradient, average, mirror, rainbow-bar)
        #[arg(long, value_enum)]
        mode: Option<MappingMode>,
        /// Ziel-Bildrate in Hz (1..=60)
        #[arg(long)]
        fps: Option<u32>,
        /// Ziel-Bildrate für synchrone RAM-Regenbogen-Laufleiste (15..=60, Standard: 32)
        #[arg(long)]
        ram_rainbow_fps: Option<u32>,
        /// Ziel-Bildrate für MSI GPU in Hz (1..=30, Standard: 7)
        #[arg(long)]
        gpu_fps: Option<u32>,
        /// GPU-Beleuchtungsmodus (auto, hardware-rainbow, hardware-magic, live)
        #[arg(long, value_enum)]
        gpu_mode: Option<GpuSyncMode>,
        /// Tempo für eingebauten GPU-Hardware-Effekt (auto, slow, mid, fast)
        #[arg(long, value_enum)]
        gpu_speed: Option<GpuSpeedSetting>,
        /// Helligkeit in Prozent (0..=100)
        #[arg(long)]
        brightness: Option<u8>,
        /// Effekt-ID für RAM manuell überschreiben
        #[arg(long)]
        effect: Option<u32>,
        /// Optionaler Pfad zur iCUESDK.x64_2019.dll
        #[arg(long)]
        sdk_dll: Option<PathBuf>,
        /// RAM-Synchronisation deaktivieren (nur GPU)
        #[arg(long)]
        no_ram: bool,
        /// RAM-DIMMs nicht synchronisieren (Effekt stattdessen durchgehend über alle Module spannen)
        #[arg(long)]
        no_ram_sync_dimms: bool,
        /// GPU-Synchronisation deaktivieren (nur RAM)
        #[arg(long)]
        no_gpu: bool,
        /// Beleuchtung bei deaktiviertem/pausiertem Sync nicht automatisch ausschalten
        #[arg(long)]
        keep_on_when_disabled: bool,
        /// Mit Windows-System-Tray-Symbol ausführen
        #[arg(long)]
        tray: bool,
    },
    /// Installiert den Connector nach %LOCALAPPDATA%\iCue Sync Connector und richtet optional Windows-Autostart ein
    Install {
        /// Tray-Connector nach der Installation nicht sofort starten
        #[arg(long)]
        no_start: bool,
        /// Windows-Autostart bei der Installation nicht aktivieren
        #[arg(long)]
        no_autostart: bool,
    },
    /// Verwaltet den Windows-Autostart (on, off, status)
    Autostart {
        /// Gewünschte Aktion: on, off oder status
        #[arg(value_enum)]
        action: AutostartAction,
    },
    /// Entfernt den Windows-Autostart-Eintrag (und stoppt optional laufenden Tray-Connector)
    Uninstall,
    /// Zeigt Installations-, Autostart- und Prozessstatus an
    Status,
}

fn main() {
    let cli = Cli::parse();
    let cfg_path = cli.config.unwrap_or_else(BridgeConfig::default_path);
    let cfg = BridgeConfig::load_or_default(&cfg_path);

    let res = match cli.command {
        Some(Commands::Probe {
            icue,
            raw_xml,
            sdk_dll,
        }) => cmd_probe(icue, raw_xml, sdk_dll.as_deref().or(cfg.sdk_dll.as_deref())),
        Some(Commands::Set {
            color,
            target,
            effect,
            dimm,
            save,
        }) => cmd_set(&color, target, effect.or(cfg.effect_id), dimm, save),
        Some(Commands::Sync {
            device,
            mode,
            fps,
            ram_rainbow_fps,
            gpu_fps,
            gpu_mode,
            gpu_speed,
            brightness,
            effect,
            sdk_dll,
            no_ram,
            no_ram_sync_dimms,
            no_gpu,
            keep_on_when_disabled,
            tray,
        }) => cmd_sync(
            cfg_path,
            device.or(cfg.device),
            mode.unwrap_or(cfg.mode),
            fps.unwrap_or(cfg.fps).clamp(1, 60),
            ram_rainbow_fps.unwrap_or(cfg.ram_rainbow_fps).clamp(15, 60),
            gpu_fps.unwrap_or(cfg.gpu_fps).clamp(1, 30),
            gpu_mode.unwrap_or(cfg.gpu_mode),
            gpu_speed.unwrap_or(cfg.gpu_speed),
            brightness.unwrap_or(cfg.brightness).min(100),
            effect.or(cfg.effect_id),
            sdk_dll.or(cfg.sdk_dll),
            if no_ram { false } else { cfg.sync_ram },
            if no_ram_sync_dimms {
                false
            } else {
                cfg.ram_sync_dimms
            },
            cfg.ram_hw_resync_secs,
            cfg.game_mode_hw_rainbow,
            if no_gpu { false } else { cfg.sync_gpu },
            if keep_on_when_disabled {
                false
            } else {
                cfg.off_when_disabled
            },
            tray,
        ),
        Some(Commands::Install {
            no_start,
            no_autostart,
        }) => cmd_install(!no_start, !no_autostart),
        Some(Commands::Autostart { action }) => cmd_autostart(action),
        Some(Commands::Uninstall) => cmd_uninstall(),
        Some(Commands::Status) => cmd_status(),
        None => cmd_sync(
            cfg_path,
            cfg.device,
            cfg.mode,
            cfg.fps.clamp(1, 60),
            cfg.ram_rainbow_fps.clamp(15, 60),
            cfg.gpu_fps.clamp(1, 30),
            cfg.gpu_mode,
            cfg.gpu_speed,
            cfg.brightness.min(100),
            cfg.effect_id,
            cfg.sdk_dll,
            cfg.sync_ram,
            cfg.ram_sync_dimms,
            cfg.ram_hw_resync_secs,
            cfg.game_mode_hw_rainbow,
            cfg.sync_gpu,
            cfg.off_when_disabled,
            true,
        ),
    };

    if let Err(e) = res {
        eprintln!("Fehler: {e}");
        std::process::exit(1);
    }
}

fn cmd_install(start_now: bool, enable_autostart: bool) -> Result<(), String> {
    let dir = autostart::install_and_register(start_now, enable_autostart)?;
    println!("Installiert nach: {}", dir.display());
    if enable_autostart {
        println!(
            "Autostart registriert: HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\\{}",
            autostart::AUTOSTART_VALUE_NAME
        );
    } else {
        println!("Autostart deaktiviert (--no-autostart).");
    }
    if start_now {
        println!(
            "Hintergrund-Tray-Connector ({}) gestartet.",
            autostart::TRAY_EXE_NAME
        );
    }
    Ok(())
}

fn cmd_autostart(action: AutostartAction) -> Result<(), String> {
    match action {
        AutostartAction::On => {
            autostart::set_autostart_enabled(true)?;
            println!(
                "Autostart aktiviert: {}",
                autostart::query_hkcu_autostart()?.unwrap_or_default()
            );
        }
        AutostartAction::Off => {
            autostart::set_autostart_enabled(false)?;
            println!("Autostart deaktiviert.");
        }
        AutostartAction::Status => {
            if let Some(cmd) = autostart::query_hkcu_autostart()? {
                println!("Autostart: aktiv ({cmd})");
            } else {
                println!("Autostart: deaktiviert");
            }
        }
    }
    Ok(())
}

fn cmd_uninstall() -> Result<(), String> {
    let _ = std::process::Command::new("taskkill")
        .args(["/IM", autostart::TRAY_EXE_NAME, "/F"])
        .output();
    let removed = autostart::remove_hkcu_autostart()?;
    if removed {
        println!(
            "Autostart-Eintrag '{}' entfernt.",
            autostart::AUTOSTART_VALUE_NAME
        );
    } else {
        println!("Kein Autostart-Eintrag vorhanden.");
    }
    println!(
        "Falls gewünscht, kann der Installationsordner manuell gelöscht werden: {}",
        autostart::install_dir().display()
    );
    Ok(())
}

fn cmd_status() -> Result<(), String> {
    let dir = autostart::install_dir();
    let autostart_val = autostart::query_hkcu_autostart()?;
    let running = autostart::is_tray_running();
    let log_path = logging::default_log_path();

    println!("=== iCue Sync Connector Status ===");
    println!("Installationsordner : {}", dir.display());
    println!(
        "Autostart (HKCU Run): {}",
        autostart_val.as_deref().unwrap_or("nicht registriert")
    );
    println!(
        "Hintergrundprozess  : {}",
        if running {
            "läuft (icue-sync-connector-tray.exe)"
        } else {
            "nicht aktiv"
        }
    );
    println!("Logdatei            : {}", log_path.display());

    println!("\n=== Standalone-Unabhängigkeit (ohne MSI Mystic Light) ===");
    let ram_ok = ComSession::new()
        .and_then(|c| c.enumerate_devices())
        .map(|d| format!("OK ({} DIMM(s) über ENE_DRAM_RGB_AIO / AacHal_x64.dll)", d.len()))
        .unwrap_or_else(|e| format!("Fehler ({e})"));
    let gpu_ok = NvApiSession::new()
        .and_then(|s| s.find_msi_v2_gpus())
        .map(|gpus| {
            if let Some(g) = gpus.first() {
                format!(
                    "OK ({}, Chip=0x{:04X}, FW={}, direkt über nvapi64.dll)",
                    g.name,
                    g.chip_id.unwrap_or(0),
                    g.format_fw_version()
                )
            } else {
                "Keine MSI V2 GPU erkannt".to_string()
            }
        })
        .unwrap_or_else(|e| format!("Fehler ({e})"));
    println!("RAM-Anbindung       : {ram_ok}");
    println!("GPU-Anbindung       : {gpu_ok}");
    println!("MSI Mystic Light    : nicht benötigt (kann vollständig deinstalliert werden)");

    let conflicts = autostart::detect_conflicting_processes();
    if !conflicts.is_empty() {
        println!(
            "WARNUNG (Konflikt)  : Folgende Prozesse laufen noch und können Farben überschreiben: {}",
            conflicts.join(", ")
        );
    }
    Ok(())
}

fn cmd_probe(check_icue: bool, raw_xml: bool, sdk_dll: Option<&Path>) -> Result<(), String> {
    println!("=== ENE DRAM HAL (AacHal_x64.dll) ===");
    let com = ComSession::new()?;
    let devices = com.enumerate_devices()?;
    println!("Gefundene RAM-Geräte: {}", devices.len());
    let mut total_leds = 0usize;
    for dev in &devices {
        total_leds += dev.led_count();
        println!(
            "  [{}] Name='{}' | LEDs={} | SMB={}",
            dev.index,
            dev.name(),
            dev.led_count(),
            dev.capability
                .as_ref()
                .and_then(|c| c.smb_device_address.as_deref())
                .unwrap_or("-")
        );
        if let Some(cap) = &dev.capability {
            println!(
                "      Empfohlene Direct/Static Effect-ID: 0x{:X} ({})",
                cap.pick_direct_effect_id(),
                cap.pick_direct_effect_id()
            );
            for eff in &cap.supported_effects {
                println!(
                    "      - Effect 0x{:02X} ({:3}): {:22} | custom_color={} | sync={} | speed={} | dir={}",
                    eff.id,
                    eff.id,
                    eff.name,
                    eff.customized_color,
                    eff.synchronizable,
                    eff.speed_supported,
                    eff.direction_supported
                );
            }
            if raw_xml {
                println!(
                    "      --- RAW XML ---\n{}\n      ---------------",
                    cap.raw_xml
                );
            }
        }
    }
    println!("Gesamte RAM-LEDs über alle Geräte: {total_leds}");

    println!("\n=== MSI GPU V2 (NVAPI I2C) ===");
    match NvApiSession::new().and_then(|s| s.find_msi_v2_gpus()) {
        Ok(gpus) if gpus.is_empty() => {
            println!("Keine unterstützte MSI V2 GPU erkannt.");
        }
        Ok(gpus) => {
            println!("Gefundene MSI V2 GPUs: {}", gpus.len());
            for (i, g) in gpus.iter().enumerate() {
                let chip_str = g
                    .chip_id
                    .map(|c| format!("0x{c:04X}"))
                    .unwrap_or_else(|| "unbekannt".to_string());
                println!(
                    "  [{}] {} | PCI {:04X}:{:04X} | SUBSYS {:04X}:{:04X} | I2C=0x{:02X} | Chip={} | FW={}",
                    i,
                    g.name,
                    g.vendor_id,
                    g.device_id,
                    g.subsys_vendor_id,
                    g.subsys_device_id,
                    g.i2c_addr,
                    chip_str,
                    g.format_fw_version()
                );
            }
        }
        Err(e) => println!("NVAPI nicht verfügbar: {e}"),
    }

    if check_icue {
        println!("\n=== Corsair iCUE SDK v4 ===");
        match IcueClient::load(sdk_dll) {
            Ok(mut client) => match client.connect(Duration::from_secs(3)) {
                Ok((state, details)) => {
                    println!("Session-Status: {:?} ({})", state, state.describe());
                    println!(
                        "SDK Client: {}.{}.{} | Server: {}.{}.{} | iCUE Host: {}.{}.{}",
                        details.client_version.major,
                        details.client_version.minor,
                        details.client_version.patch,
                        details.server_version.major,
                        details.server_version.minor,
                        details.server_version.patch,
                        details.server_host_version.major,
                        details.server_host_version.minor,
                        details.server_host_version.patch,
                    );
                    if state == CorsairSessionState::Connected {
                        let icue_devs = client.list_devices()?;
                        println!("Gefundene Corsair-Geräte: {}", icue_devs.len());
                        for (i, d) in icue_devs.iter().enumerate() {
                            println!(
                                "  [{}] {} ({}) | LEDs={} | Channels={} | ID={}",
                                i, d.model, d.type_name(), d.led_count, d.channel_count, d.id
                            );
                        }
                    }
                }
                Err(e) => println!("iCUE Verbindung fehlgeschlagen: {e}"),
            },
            Err(e) => println!("iCUE SDK DLL konnte nicht geladen werden: {e}"),
        }
    }

    Ok(())
}

fn cmd_set(
    color_spec: &str,
    target: SetTarget,
    effect_override: Option<u32>,
    dimm: Option<usize>,
    save: bool,
) -> Result<(), String> {
    if matches!(target, SetTarget::All | SetTarget::Ram) {
        let com = ComSession::new()?;
        let devices = com.enumerate_devices()?;
        if devices.is_empty() {
            if target == SetTarget::Ram {
                return Err("Keine ENE DRAM RGB-Geräte über AacHal_x64.dll gefunden".to_string());
            }
        } else {
            let targets: Vec<&AacLedDevice> = match dimm {
                Some(idx) => {
                    let d = devices.get(idx).ok_or_else(|| {
                        format!(
                            "DIMM-Index {idx} existiert nicht (verfügbar: 0..{})",
                            devices.len()
                        )
                    })?;
                    vec![d]
                }
                None => devices.iter().collect(),
            };

            let total_leds: usize = targets.iter().map(|d| d.led_count()).sum();
            let palette = parse_hex_colors(color_spec, total_leds)?;

            let mut offset = 0usize;
            for dev in targets {
                let count = dev.led_count();
                let eff_id = effect_override.unwrap_or_else(|| {
                    dev.capability
                        .as_ref()
                        .map(|c| c.pick_direct_effect_id())
                        .unwrap_or(0)
                });
                let slice = &palette[offset..offset + count];
                dev.set_colors(eff_id, slice)?;
                println!(
                    "RAM DIMM [{}] '{}' ({} LEDs) mit Effect 0x{:X} gesetzt.",
                    dev.index,
                    dev.name(),
                    count,
                    eff_id
                );
                offset += count;
            }
        }
    }

    if matches!(target, SetTarget::All | SetTarget::Gpu) {
        let gpus = NvApiSession::new()?.find_msi_v2_gpus()?;
        if gpus.is_empty() {
            if target == SetTarget::Gpu {
                return Err("Keine unterstützte MSI V2 GPU erkannt".to_string());
            }
        } else {
            let stops = parse_hex_colors(color_spec, 8)?;
            let avg = map_colors(&stops, 1, MappingMode::Average, 100)[0];
            for g in &gpus {
                g.set_color(avg.0, avg.1, avg.2)?;
                if save {
                    g.save_to_flash()?;
                }
                println!(
                    "GPU '{}' auf RGB({}, {}, {}){} gesetzt.",
                    g.name,
                    avg.0,
                    avg.1,
                    avg.2,
                    if save { " (gespeichert)" } else { "" }
                );
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn cmd_sync(
    config_path: PathBuf,
    device_filter: Option<String>,
    mode: MappingMode,
    fps: u32,
    ram_rainbow_fps: u32,
    gpu_fps: u32,
    gpu_mode: GpuSyncMode,
    gpu_speed: GpuSpeedSetting,
    brightness: u8,
    effect_override: Option<u32>,
    sdk_dll: Option<PathBuf>,
    sync_ram: bool,
    ram_sync_dimms: bool,
    ram_hw_resync_secs: u32,
    game_mode_hw_rainbow: bool,
    sync_gpu: bool,
    off_when_disabled: bool,
    use_tray: bool,
) -> Result<(), String> {
    logging::init(None, true);

    let Some(_guard) = SingleInstanceGuard::try_acquire()? else {
        return Err(
            "Es läuft bereits eine Instanz von iCue Sync Connector (icue-sync-connector / icue-sync-connector-tray)."
                .to_string(),
        );
    };
    autostart::set_below_normal_priority();

    let shared = SharedSyncState::new(
        device_filter.clone(),
        mode,
        brightness,
        fps,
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
        config_path,
    );
    install_ctrlc_handler(&shared);

    let worker_shared = shared.clone();
    let handle = thread::spawn(move || {
        if let Err(e) = sync_engine::run_sync_worker(
            worker_shared.clone(),
            device_filter,
            effect_override,
            sdk_dll.as_deref(),
        ) {
            logging::log_error(&format!("Sync-Worker beendet mit Fehler: {e}"));
            worker_shared.set_status(format!("Fehler: {e}"));
            worker_shared.running.store(false, Ordering::Relaxed);
        }
    });

    if use_tray {
        println!("iCue Sync Connector gestartet (System Tray aktiv).");
        tray::run_tray_loop(shared.clone())?;
        shared.running.store(false, Ordering::Relaxed);
    } else {
        println!(
            "iCue Sync Connector gestartet (Modus={}, {} FPS, Helligkeit={}%, RAM={}, GPU={}). Beenden mit Strg+C.",
            mode.label(),
            fps,
            brightness,
            sync_ram,
            sync_gpu
        );
        while shared.running.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(200));
        }
    }

    let _ = handle.join();
    Ok(())
}
