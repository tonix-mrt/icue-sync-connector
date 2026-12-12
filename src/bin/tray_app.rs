#![windows_subsystem = "windows"]

use icue_sync_connector::autostart::{self, SingleInstanceGuard};
use icue_sync_connector::config::BridgeConfig;
use icue_sync_connector::logging;
use icue_sync_connector::sync_engine;
use icue_sync_connector::tray::{self, SharedSyncState};
use std::sync::atomic::Ordering;
use std::thread;

fn main() {
    logging::init(None, false);

    let _guard = match SingleInstanceGuard::try_acquire() {
        Ok(Some(g)) => g,
        Ok(None) => {
            logging::log_info("iCue Sync Connector läuft bereits (Single-Instance-Guard) – beende.");
            return;
        }
        Err(e) => {
            logging::log_error(&format!("Single-Instance-Prüfung fehlgeschlagen: {e}"));
            return;
        }
    };

    autostart::set_below_normal_priority();

    let cfg_path = BridgeConfig::default_path();
    let cfg = BridgeConfig::load_or_default(&cfg_path);
    logging::log_info(&format!(
        "iCue Sync Connector gestartet (Config={}, Modus={}, DIMMs-Synchron={}, {} FPS, GPU={} Hz, GPU-Modus={}, Helligkeit={}%, Aus-bei-Deaktivierung={}).",
        cfg_path.display(),
        cfg.mode.label(),
        if cfg.ram_sync_dimms { "an" } else { "aus" },
        cfg.fps.clamp(1, 60),
        cfg.gpu_fps.clamp(1, 30),
        cfg.gpu_mode.label(),
        cfg.brightness.min(100),
        if cfg.off_when_disabled { "an" } else { "aus" }
    ));

    let shared = SharedSyncState::new(
        cfg.device.clone(),
        cfg.mode,
        cfg.brightness.min(100),
        cfg.fps.clamp(1, 60),
        cfg.ram_rainbow_fps.clamp(15, 60),
        cfg.gpu_fps.clamp(1, 30),
        cfg.gpu_mode,
        cfg.gpu_speed,
        cfg.sync_ram,
        cfg.ram_sync_dimms,
        cfg.ram_hw_resync_secs,
        cfg.game_mode_hw_rainbow,
        cfg.sync_gpu,
        cfg.off_when_disabled,
        cfg_path,
    );

    let worker_shared = shared.clone();
    let device_filter = cfg.device.clone();
    let effect_id = cfg.effect_id;
    let sdk_dll = cfg.sdk_dll.clone();

    let handle = thread::spawn(move || {
        if let Err(e) = sync_engine::run_sync_worker(
            worker_shared.clone(),
            device_filter,
            effect_id,
            sdk_dll.as_deref(),
        ) {
            logging::log_error(&format!("Sync-Worker beendet mit Fehler: {e}"));
            worker_shared.set_status(format!("Fehler: {e}"));
            worker_shared.running.store(false, Ordering::Relaxed);
        }
    });

    if let Err(e) = tray::run_tray_loop(shared.clone()) {
        logging::log_error(&format!("Tray-Loop Fehler: {e}"));
    }

    shared.running.store(false, Ordering::Relaxed);
    let _ = handle.join();
    logging::log_info("iCue Sync Connector beendet.");
}
