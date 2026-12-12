use crate::aac_hal::ComSession;
use crate::config::{BridgeConfig, GpuSpeedSetting, GpuSyncMode};
use crate::icue_sdk::{CorsairError, CorsairLedColor, CorsairSessionState, IcueClient, IcueDevice};
use crate::logging;
use crate::mapper::{map_colors, render_rainbow_bar_into, should_send, MappingMode};
use crate::msi_gpu::{
    quantize_hw_brightness, GpuEffectSpeed, GpuHardwareEffect, MsiGpuDevice, NvApiSession,
};
use crate::tray::{SharedSyncState, SyncRuntimeSettings};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const GPU_DEADBAND_THRESHOLD: u8 = 1;
const RAM_RAINBOW_DEG_PER_SEC: f32 = 120.0;
const QUNS_BUSY: u32 = 2;
const QUNS_RUNNING_D3D_FULL_SCREEN: u32 = 3;

#[link(name = "winmm")]
extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

#[link(name = "shell32")]
extern "system" {
    fn SHQueryUserNotificationState(pquns: *mut u32) -> i32;
}

/// Returns true when Windows reports an active fullscreen app or Direct3D game
/// (`QUNS_BUSY` or `QUNS_RUNNING_D3D_FULL_SCREEN`).
pub fn is_fullscreen_app_active() -> bool {
    let mut state: u32 = 0;
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    hr == 0 && matches!(state, QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN)
}

struct HighResTimerGuard {
    period_ms: u32,
}

impl HighResTimerGuard {
    fn acquire(period_ms: u32) -> Option<Self> {
        let p = period_ms.clamp(1, 15);
        if unsafe { timeBeginPeriod(p) } == 0 {
            Some(Self { period_ms: p })
        } else {
            None
        }
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(self.period_ms);
        }
    }
}

/// Returns the Windows timer period override (if any) needed for the active RAM marquee rate.
/// `32 FPS` aligns with two default 15.625 ms Windows ticks and requires no global timer boost.
pub fn desired_timer_period_ms(ram_sw_rainbow_active: bool, target_fps: u32) -> Option<u32> {
    if !ram_sw_rainbow_active || target_fps <= 32 {
        None
    } else if target_fps <= 42 {
        Some(4)
    } else {
        Some(2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetAction {
    Sync,
    TurnOff,
    Idle,
}

/// Decides whether a target should sync live colors, turn LEDs off once, or stay idle.
pub fn decide_target_action(
    target_enabled: bool,
    paused: bool,
    off_when_disabled: bool,
    already_off: bool,
) -> TargetAction {
    if target_enabled && !paused {
        TargetAction::Sync
    } else if off_when_disabled && !already_off {
        TargetAction::TurnOff
    } else {
        TargetAction::Idle
    }
}

/// Returns true when RAM `RainbowBar` should run on the ENE onboard hardware Rainbow MCU.
/// When `ram_sync_dimms` is enabled, both DIMMs are driven from the PC quartz clock at high FPS
/// (`Manual` fast-path) so left and right sticks run at the exact same speed with zero drift.
pub fn should_use_ram_hw_rainbow(
    mode: MappingMode,
    brightness: u8,
    src_all_black: bool,
    all_dimms_support_hw_rainbow: bool,
    ram_sync_dimms: bool,
    icue_is_rainbow: bool,
) -> bool {
    mode == MappingMode::RainbowBar
        && brightness > 0
        && !src_all_black
        && all_dimms_support_hw_rainbow
        && !ram_sync_dimms
        && icue_is_rainbow
}

/// Returns true when synced RAM `RainbowBar` should run on the 50 FPS PC quartz-clock path
/// (requires iCUE to actually be running a rainbow cycle).
pub fn should_use_ram_sw_rainbow_bar(
    mode: MappingMode,
    brightness: u8,
    src_all_black: bool,
    ram_sync_dimms: bool,
    icue_is_rainbow: bool,
) -> bool {
    mode == MappingMode::RainbowBar
        && brightness > 0
        && !src_all_black
        && ram_sync_dimms
        && icue_is_rainbow
}

/// Computes the quartz-clock phase angle (degrees `0..360`) for `RainbowBar`.
pub fn rainbow_bar_phase_deg(elapsed_secs: f32) -> f32 {
    (elapsed_secs * RAM_RAINBOW_DEG_PER_SEC).rem_euclid(360.0)
}

/// Computes the worker loop rate: uses `ram_rainbow_fps` when quartz-clock synced `RainbowBar` is active.
pub fn effective_loop_fps(
    base_fps: u32,
    ram_sync_active: bool,
    mode: MappingMode,
    brightness: u8,
    ram_sync_dimms: bool,
    icue_is_rainbow: bool,
    ram_rainbow_fps: u32,
) -> u32 {
    let clamped = base_fps.clamp(1, 60);
    if ram_sync_active
        && mode == MappingMode::RainbowBar
        && brightness > 0
        && ram_sync_dimms
        && icue_is_rainbow
    {
        ram_rainbow_fps.clamp(15, 60).max(clamped)
    } else {
        clamped
    }
}

/// Ensures `((tick / 30) % 255) != 0`, because `AURACtrlDDR5::Synchronize` in `AacHal_x64.dll`
/// rejects phase 0 with `E_FAIL (0x80004005)` instead of writing ENE sync register `0xE0F2`.
pub fn valid_ene_sync_tick(elapsed_ms: u64) -> u64 {
    if (elapsed_ms / 30) % 255 == 0 {
        elapsed_ms.saturating_add(30)
    } else {
        elapsed_ms
    }
}

/// Maps source LEDs to all RAM DIMMs either identically per DIMM (`sync_dimms = true`,
/// so left and right sticks show the exact same pattern) or continuously across all DIMMs
/// (`sync_dimms = false`).
pub fn map_ram_frame(
    src_colors: &[(u8, u8, u8)],
    dimm_led_counts: &[usize],
    mode: MappingMode,
    brightness: u8,
    sync_dimms: bool,
) -> Vec<(u8, u8, u8)> {
    let total_leds: usize = dimm_led_counts.iter().sum();
    if total_leds == 0 {
        return Vec::new();
    }
    if sync_dimms {
        let mut out = Vec::with_capacity(total_leds);
        for &cnt in dimm_led_counts {
            out.extend(map_colors(src_colors, cnt, mode, brightness));
        }
        out
    } else {
        map_colors(src_colors, total_leds, mode, brightness)
    }
}

/// Computes the minimum delay between IT8232 GPU I2C commits for a given Hz target.
pub fn gpu_interval_from_fps(gpu_fps: u32) -> Duration {
    let clamped = gpu_fps.clamp(1, 30) as u64;
    Duration::from_millis((1000 / clamped).max(33))
}

/// Picks the Corsair source device. When no filter is set, prefers the device with the highest `led_count`.
pub fn pick_source_device(devices: &[IcueDevice], filter: Option<&str>) -> Option<IcueDevice> {
    let mut with_leds: Vec<&IcueDevice> = devices.iter().filter(|d| d.led_count > 0).collect();
    if let Some(f) = filter {
        let needle = f.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            if let Some(found) = with_leds.iter().find(|d| {
                d.model.to_ascii_lowercase().contains(&needle)
                    || d.id.to_ascii_lowercase().contains(&needle)
            }) {
                return Some((*found).clone());
            }
        }
    }
    with_leds.sort_by(|a, b| b.led_count.cmp(&a.led_count).then_with(|| a.model.cmp(&b.model)));
    with_leds.into_iter().next().cloned()
}

/// Returns true if the GPU color changed significantly (`>= threshold` on any channel) or hit an exact boundary `(0,0,0)` / `(255,255,255)`.
pub fn gpu_color_changed(
    prev: Option<(u8, u8, u8)>,
    next: (u8, u8, u8),
    threshold: u8,
) -> bool {
    let Some(p) = prev else {
        return true;
    };
    if p == next {
        return false;
    }
    if next == (0, 0, 0) || next == (255, 255, 255) {
        return true;
    }
    let dr = p.0.abs_diff(next.0);
    let dg = p.1.abs_diff(next.1);
    let db = p.2.abs_diff(next.2);
    dr.max(dg).max(db) >= threshold
}

/// Converts 8-bit RGB to HSV `(hue_deg 0..360, sat 0..1, val 0..1)`.
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let sat = if max <= 0.0 { 0.0 } else { delta / max };
    let hue = if delta <= 1e-6 {
        0.0
    } else if (max - rf).abs() < 1e-6 {
        60.0 * (((gf - bf) / delta).rem_euclid(6.0))
    } else if (max - gf).abs() < 1e-6 {
        60.0 * (((bf - rf) / delta) + 2.0)
    } else {
        60.0 * (((rf - gf) / delta) + 4.0)
    };
    (hue, sat, max)
}

fn signed_hue_delta(from_deg: f32, to_deg: f32) -> f32 {
    let mut d = (to_deg - from_deg).rem_euclid(360.0);
    if d > 180.0 {
        d -= 360.0;
    }
    d
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RainbowState {
    Inactive,
    Active {
        speed: GpuEffectSpeed,
        reverse_direction: bool,
    },
}

/// Sliding-window hue velocity detector that distinguishes iCUE rainbow cycles from static/other effects.
pub struct RainbowDetector {
    samples: VecDeque<(Instant, (u8, u8, u8), f32, f32, f32)>,
    active: bool,
    last_speed: GpuEffectSpeed,
    last_reverse: bool,
    pending_speed: Option<(GpuEffectSpeed, Instant)>,
}

impl Default for RainbowDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl RainbowDetector {
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            active: false,
            last_speed: GpuEffectSpeed::Mid,
            last_reverse: false,
            pending_speed: None,
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
        self.active = false;
        self.pending_speed = None;
    }

    pub fn observe(&mut self, now: Instant, rgb: (u8, u8, u8)) -> RainbowState {
        let (h, s, v) = rgb_to_hsv(rgb.0, rgb.1, rgb.2);
        self.samples.push_back((now, rgb, h, s, v));
        while let Some((ts, _, _, _, _)) = self.samples.front() {
            if now.saturating_duration_since(*ts) > Duration::from_millis(9000) {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        // Immediate black-exit when the last 2 consecutive samples are black
        let trailing_black = self
            .samples
            .iter()
            .rev()
            .take_while(|(_, c, _, _, _)| *c == (0, 0, 0))
            .count();
        if trailing_black >= 2 {
            self.active = false;
            self.pending_speed = None;
            return RainbowState::Inactive;
        }

        let n = self.samples.len();
        let Some(newest) = self.samples.back() else {
            return RainbowState::Inactive;
        };
        let Some(oldest) = self.samples.front() else {
            return RainbowState::Inactive;
        };
        let dt = newest.0.saturating_duration_since(oldest.0).as_secs_f32();

        let speed_from_deg_per_sec = |dps: f32| -> GpuEffectSpeed {
            if dps < 25.0 {
                GpuEffectSpeed::Slow
            } else if dps <= 85.0 {
                GpuEffectSpeed::Mid
            } else {
                GpuEffectSpeed::Fast
            }
        };

        if !self.active {
            // Require the latest sample to be strongly chromatic (`sat >= 0.50 && val >= 0.15`).
            if newest.3 < 0.50 || newest.4 < 0.15 || n < 10 {
                return RainbowState::Inactive;
            }

            // Walk backwards to find the longest unbroken smooth chromatic monotonic suffix.
            let mut suffix_start = n - 1;
            let mut signed_sum = 0.0f32;
            let mut abs_sum = 0.0f32;
            let init_sector = ((newest.2.rem_euclid(360.0) / 60.0) as u32) % 6;
            let mut sector_mask: u8 = 1u8 << init_sector;

            for idx in (0..(n - 1)).rev() {
                let (_, _, o_h, o_s, o_v) = self.samples[idx];
                if o_s < 0.50 || o_v < 0.15 {
                    break;
                }
                let n_h = self.samples[idx + 1].2;
                let d = signed_hue_delta(o_h, n_h);
                if d.abs() > 45.0 {
                    break;
                }
                let next_signed = signed_sum + d;
                let next_abs = abs_sum + d.abs();
                if next_abs >= 30.0 && (next_signed.abs() / next_abs) < 0.85 {
                    break;
                }
                signed_sum = next_signed;
                abs_sum = next_abs;
                suffix_start = idx;
                let sec = ((o_h.rem_euclid(360.0) / 60.0) as u32) % 6;
                sector_mask |= 1u8 << sec;
            }

            let suffix_count = n - suffix_start;
            let suffix_dt = newest
                .0
                .saturating_duration_since(self.samples[suffix_start].0)
                .as_secs_f32();
            let monotonicity = signed_sum.abs() / abs_sum.max(1.0);

            let mut recent_10_signed = 0.0f32;
            for idx in suffix_start..(n - 1) {
                let (o_ts, _, o_h, _, _) = self.samples[idx];
                let (n_ts, _, n_h, _, _) = self.samples[idx + 1];
                if now.saturating_duration_since(n_ts) <= Duration::from_millis(1000)
                    && now.saturating_duration_since(o_ts) <= Duration::from_millis(1200)
                {
                    recent_10_signed += signed_hue_delta(o_h, n_h);
                }
            }

            if suffix_dt >= 1.2
                && suffix_count >= 10
                && signed_sum.abs() >= 210.0
                && monotonicity >= 0.92
                && sector_mask.count_ones() >= 4
                && (recent_10_signed * signed_sum.signum()) >= 12.0
            {
                let dps = signed_sum.abs() / suffix_dt.max(0.1);
                self.active = true;
                self.last_speed = speed_from_deg_per_sec(dps);
                self.last_reverse = signed_sum < 0.0;
                self.pending_speed = None;
                return RainbowState::Active {
                    speed: self.last_speed,
                    reverse_direction: self.last_reverse,
                };
            }
            return RainbowState::Inactive;
        }

        // Currently active: fast exit checks on profile switches, jumps, reversals, static/white/black/breathing.
        let expected_sign = if self.last_reverse { -1.0f32 } else { 1.0f32 };

        // Immediate jump exit (e.g. abrupt profile switch to another chromatic color).
        // Scale the forward jump limit with `step_dt` so a brief scheduler/SMBus pause
        // during a fast rainbow sweep does not trigger a false exit.
        if n >= 2 {
            let prev = self.samples[n - 2];
            if prev.3 >= 0.35 && prev.4 >= 0.12 && newest.3 >= 0.35 && newest.4 >= 0.12 {
                let d = signed_hue_delta(prev.2, newest.2);
                let step_dt = newest.0.saturating_duration_since(prev.0).as_secs_f32();
                let forward_limit = (55.0f32).max(step_dt * 260.0).min(150.0);
                let is_jump = if d * expected_sign < 0.0 {
                    d.abs() > 55.0
                } else {
                    d.abs() > forward_limit
                };
                if is_jump {
                    self.active = false;
                    self.pending_speed = None;
                    return RainbowState::Inactive;
                }
            }
        }

        // Static color exit over the last 0.7s and non-chromatic check over 0.7s
        let mut recent_07_total = 0usize;
        let mut recent_07_chromatic = 0usize;
        let mut max_diff_07 = 0u8;
        for (ts, c, _, sat, val) in self.samples.iter() {
            if now.saturating_duration_since(*ts) <= Duration::from_millis(700) {
                recent_07_total += 1;
                if *sat >= 0.35 && *val >= 0.12 {
                    recent_07_chromatic += 1;
                }
                max_diff_07 = max_diff_07
                    .max(c.0.abs_diff(rgb.0))
                    .max(c.1.abs_diff(rgb.1))
                    .max(c.2.abs_diff(rgb.2));
            }
        }
        if dt >= 0.7 && recent_07_total >= 2 && max_diff_07 <= 4 {
            self.active = false;
            self.pending_speed = None;
            return RainbowState::Inactive;
        }
        if recent_07_total >= 3 && (recent_07_chromatic * 10) < (recent_07_total * 3) {
            self.active = false;
            self.pending_speed = None;
            return RainbowState::Inactive;
        }

        let mut r10_signed = 0.0f32;
        let mut r10_abs = 0.0f32;
        let mut r15_signed = 0.0f32;
        let mut r24_signed = 0.0f32;
        let mut r24_first_ts: Option<Instant> = None;

        for idx in 0..(n - 1) {
            let (o_ts, _, o_h, o_s, o_v) = self.samples[idx];
            let (n_ts, _, n_h, n_s, n_v) = self.samples[idx + 1];
            if o_s < 0.35 || o_v < 0.12 || n_s < 0.35 || n_v < 0.12 {
                continue;
            }
            let d = signed_hue_delta(o_h, n_h);
            let age = now.saturating_duration_since(n_ts);
            if age <= Duration::from_millis(1000) {
                r10_signed += d;
                r10_abs += d.abs();
            }
            if age <= Duration::from_millis(1500) {
                r15_signed += d;
            }
            if age <= Duration::from_millis(2400) {
                r24_signed += d;
                if r24_first_ts.is_none() {
                    r24_first_ts = Some(o_ts);
                }
            }
        }

        if (r10_abs >= 25.0 && (r10_signed * expected_sign) < 0.0)
            || (r10_abs >= 30.0 && (r10_signed.abs() / r10_abs) < 0.55)
        {
            self.active = false;
            self.pending_speed = None;
            return RainbowState::Inactive;
        }
        if dt >= 1.5 && (r15_signed * expected_sign) < 12.0 {
            self.active = false;
            self.pending_speed = None;
            return RainbowState::Inactive;
        }

        if let Some(t_first) = r24_first_ts {
            let r24_dt = newest.0.saturating_duration_since(t_first).as_secs_f32();
            if r24_dt >= 0.9 && r24_signed.abs() >= 15.0 {
                let cand_speed = speed_from_deg_per_sec(r24_signed.abs() / r24_dt.max(0.1));
                if cand_speed != self.last_speed {
                    match self.pending_speed {
                        Some((ps, since)) if ps == cand_speed => {
                            if now.saturating_duration_since(since) >= Duration::from_millis(1800) {
                                self.last_speed = cand_speed;
                                self.pending_speed = None;
                            }
                        }
                        _ => {
                            self.pending_speed = Some((cand_speed, now));
                        }
                    }
                } else {
                    self.pending_speed = None;
                }
            }
        }

        RainbowState::Active {
            speed: self.last_speed,
            reverse_direction: self.last_reverse,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GpuCommand {
    StaticColor(u8, u8, u8),
    HardwareEffect {
        effect: GpuHardwareEffect,
        speed: GpuEffectSpeed,
        brightness: u8,
        reverse_direction: bool,
    },
}

struct GpuMailbox {
    pending: Option<GpuCommand>,
    force_reinit: bool,
    save_off: bool,
    interval_ms: u64,
    target_seq: u64,
    done_seq: u64,
    stop: bool,
}

struct GpuWriterHandle {
    mailbox: Arc<(Mutex<GpuMailbox>, Condvar)>,
    join_handle: Option<thread::JoinHandle<()>>,
}

impl GpuWriterHandle {
    fn spawn(gpus: Vec<MsiGpuDevice>, initial_gpu_fps: u32) -> Self {
        let initial_interval = gpu_interval_from_fps(initial_gpu_fps).as_millis() as u64;
        let mailbox = Arc::new((
            Mutex::new(GpuMailbox {
                pending: None,
                force_reinit: false,
                save_off: false,
                interval_ms: initial_interval,
                target_seq: 0,
                done_seq: 0,
                stop: false,
            }),
            Condvar::new(),
        ));
        let worker_box = mailbox.clone();
        let join_handle = thread::Builder::new()
            .name("gpu-rgb-writer".to_string())
            .spawn(move || {
                let (mu, cv) = &*worker_box;
                let mut last_commit: Option<Instant> = None;
                let mut logged_err = false;
                let mut logged_first_ok = false;
                loop {
                    let (cmd, reinit, save_off, interval_ms, req_seq) = {
                        let mut guard = mu.lock().unwrap();
                        while guard.pending.is_none() && !guard.save_off && !guard.stop {
                            guard = cv.wait(guard).unwrap();
                        }
                        if guard.stop {
                            break;
                        }
                        let interval = Duration::from_millis(guard.interval_ms);
                        if let Some(prev) = last_commit {
                            let elapsed = prev.elapsed();
                            if elapsed < interval {
                                (guard, _) =
                                    cv.wait_timeout(guard, interval - elapsed).unwrap();
                                drop(guard);
                                continue;
                            }
                        }
                        let c = guard.pending.take();
                        let r = std::mem::replace(&mut guard.force_reinit, false);
                        let s = std::mem::replace(&mut guard.save_off, false);
                        let iv = guard.interval_ms;
                        let seq = guard.target_seq;
                        (c, r, s, iv, seq)
                    };

                    if save_off || cmd.is_some() {
                        let commit_start = Instant::now();
                        if save_off {
                            for gpu in &gpus {
                                match gpu.set_off().and_then(|_| gpu.save_to_flash()) {
                                    Ok(()) => {
                                        logging::log_info(&format!(
                                            "MSI GPU Standard-Beleuchtung im Flash auf AUS gespeichert ({}).",
                                            gpu.name
                                        ));
                                        logged_err = false;
                                    }
                                    Err(e) => {
                                        logging::log_error(&format!(
                                            "MSI GPU Flash-Save Fehler ({}): {e}",
                                            gpu.name
                                        ));
                                    }
                                }
                            }
                        } else if let Some(c) = cmd {
                            match c {
                                GpuCommand::StaticColor(r, g, b) => {
                                    for gpu in &gpus {
                                        if reinit {
                                            gpu.reset_mode_state();
                                        }
                                        if let Err(e) = gpu.set_color(r, g, b) {
                                            gpu.reset_mode_state();
                                            if !logged_err {
                                                logging::log_error(&format!(
                                                    "MSI GPU Write-Fehler ({}): {e}",
                                                    gpu.name
                                                ));
                                                logged_err = true;
                                            }
                                        } else {
                                            if !logged_first_ok {
                                                logging::log_info(&format!(
                                                    "MSI GPU erster Farb-Sync gesendet ({}): #{r:02X}{g:02X}{b:02X} (Intervall {} ms)",
                                                    gpu.name,
                                                    interval_ms
                                                ));
                                                logged_first_ok = true;
                                            }
                                            logged_err = false;
                                        }
                                    }
                                }
                                GpuCommand::HardwareEffect {
                                    effect,
                                    speed,
                                    brightness,
                                    reverse_direction,
                                } => {
                                    for gpu in &gpus {
                                        if let Err(e) = gpu.set_hardware_effect(
                                            effect,
                                            speed,
                                            brightness,
                                            reverse_direction,
                                        ) {
                                            if !logged_err {
                                                logging::log_error(&format!(
                                                    "MSI GPU Hardware-Effekt-Fehler ({}): {e}",
                                                    gpu.name
                                                ));
                                                logged_err = true;
                                            }
                                        } else {
                                            logged_err = false;
                                        }
                                    }
                                }
                            }
                        }
                        last_commit = Some(commit_start);
                    }

                    if let Ok(mut guard) = mu.lock() {
                        guard.done_seq = guard.done_seq.max(req_seq);
                        cv.notify_all();
                    }
                }
            })
            .ok();

        Self {
            mailbox,
            join_handle,
        }
    }

    fn send(&self, rgb: (u8, u8, u8)) {
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            guard.pending = Some(GpuCommand::StaticColor(rgb.0, rgb.1, rgb.2));
            cv.notify_one();
        }
    }

    fn send_hardware_effect(
        &self,
        effect: GpuHardwareEffect,
        speed: GpuEffectSpeed,
        brightness: u8,
        reverse_direction: bool,
    ) {
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            guard.pending = Some(GpuCommand::HardwareEffect {
                effect,
                speed,
                brightness,
                reverse_direction,
            });
            cv.notify_one();
        }
    }

    /// Sends `(0, 0, 0)` (`MODE_OFF`) and waits up to 1s for the I2C commit to finish (used on shutdown).
    fn turn_off_blocking(&self) {
        let (mu, cv) = &*self.mailbox;
        let deadline = Instant::now() + Duration::from_secs(1);
        if let Ok(mut guard) = mu.lock() {
            guard.pending = Some(GpuCommand::StaticColor(0, 0, 0));
            guard.target_seq = guard.target_seq.saturating_add(1);
            let my_seq = guard.target_seq;
            cv.notify_all();
            while guard.done_seq < my_seq && !guard.stop {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next_guard, _) = cv.wait_timeout(guard, deadline - now).unwrap();
                guard = next_guard;
            }
        }
    }

    /// Explicitly sets GPU LEDs off and persists that default into GPU onboard flash (`REG_SAVE`).
    fn save_off_to_flash(&self) {
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            guard.save_off = true;
            guard.pending = None;
            cv.notify_one();
        }
    }

    /// Updates the minimum interval between I2C commits when `gpu_fps` changes at runtime.
    pub fn set_fps(&self, gpu_fps: u32) {
        let new_ms = gpu_interval_from_fps(gpu_fps).as_millis() as u64;
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            if guard.interval_ms != new_ms {
                guard.interval_ms = new_ms;
                cv.notify_one();
            }
        }
    }

    /// Requests re-initialization of GPU static mode registers on the next write.
    pub fn request_reinit(&self) {
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            guard.force_reinit = true;
            cv.notify_one();
        }
    }
}

impl Drop for GpuWriterHandle {
    fn drop(&mut self) {
        let (mu, cv) = &*self.mailbox;
        if let Ok(mut guard) = mu.lock() {
            guard.stop = true;
            cv.notify_all();
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

fn init_msi_gpus(shared: &SharedSyncState, initial_gpu_fps: u32) -> Option<GpuWriterHandle> {
    match NvApiSession::new().and_then(|sess| sess.find_msi_v2_gpus()) {
        Ok(gpus) if !gpus.is_empty() => {
            let primary_name = gpus[0].name.clone();
            for g in &gpus {
                let chip_str = g
                    .chip_id
                    .map(|c| format!("IT{c:04X} (0x{c:04X})"))
                    .unwrap_or_else(|| "unbekannt".to_string());
                logging::log_info(&format!(
                    "MSI GPU V2 bereit: {} (PCI {:04X}:{:04X} / SUBSYS {:04X}:{:04X}, I2C 0x{:02X}, Chip={}, FW={})",
                    g.name,
                    g.vendor_id,
                    g.device_id,
                    g.subsys_vendor_id,
                    g.subsys_device_id,
                    g.i2c_addr,
                    chip_str,
                    g.format_fw_version()
                ));
            }
            shared.set_gpu_name(Some(primary_name));
            Some(GpuWriterHandle::spawn(gpus, initial_gpu_fps))
        }
        Ok(_) => {
            logging::log_info("Keine unterstützte MSI V2 GPU erkannt – Sync läuft nur für RAM.");
            shared.set_gpu_name(None);
            None
        }
        Err(e) => {
            logging::log_info(&format!("NVAPI GPU-Erkennung übersprungen ({e})."));
            shared.set_gpu_name(None);
            None
        }
    }
}

fn apply_ram_off(
    ram_devices: &[crate::aac_hal::AacLedDevice],
    ram_effects: &[u32],
    last_ram_frame: &mut Option<Vec<(u8, u8, u8)>>,
    ram_is_off: &mut bool,
) {
    if !ram_devices.is_empty() {
        for (dev, &eff_id) in ram_devices.iter().zip(ram_effects.iter()) {
            let zeros = vec![(0u8, 0u8, 0u8); dev.led_count()];
            if let Err(e) = dev.set_colors(eff_id, &zeros) {
                logging::log_error(&format!(
                    "RAM-Write-Fehler beim Ausschalten (DIMM {}): {e}",
                    dev.index
                ));
            }
        }
        logging::log_info("RAM-Beleuchtung ausgeschaltet (Sync deaktiviert/pausiert).");
    }
    *last_ram_frame = None;
    *ram_is_off = true;
}

fn apply_gpu_off(
    gpu_writer: Option<&GpuWriterHandle>,
    last_gpu_color: &mut Option<(u8, u8, u8)>,
    gpu_is_off: &mut bool,
    blocking: bool,
) {
    if let Some(writer) = gpu_writer {
        if blocking {
            writer.turn_off_blocking();
        } else {
            writer.send((0, 0, 0));
        }
        logging::log_info("GPU-Beleuchtung ausgeschaltet (Sync deaktiviert/pausiert).");
    }
    *last_gpu_color = Some((0, 0, 0));
    *gpu_is_off = true;
}

fn read_settings(shared: &SharedSyncState) -> SyncRuntimeSettings {
    shared
        .settings
        .lock()
        .map(|s| s.clone())
        .unwrap_or(SyncRuntimeSettings {
            device_filter: None,
            mode: MappingMode::Gradient,
            brightness: 100,
            fps: 15,
            ram_rainbow_fps: 32,
            gpu_fps: 7,
            gpu_mode: GpuSyncMode::Auto,
            gpu_speed: GpuSpeedSetting::Auto,
            sync_ram: true,
            ram_sync_dimms: true,
            ram_hw_resync_secs: 15,
            game_mode_hw_rainbow: true,
            sync_gpu: true,
            off_when_disabled: true,
        })
}

fn pick_hw_speed(setting: GpuSpeedSetting, detected: Option<GpuEffectSpeed>) -> GpuEffectSpeed {
    match setting {
        GpuSpeedSetting::Slow => GpuEffectSpeed::Slow,
        GpuSpeedSetting::Mid => GpuEffectSpeed::Mid,
        GpuSpeedSetting::Fast => GpuEffectSpeed::Fast,
        GpuSpeedSetting::Auto => detected.unwrap_or(GpuEffectSpeed::Mid),
    }
}

pub fn run_sync_worker(
    shared: Arc<SharedSyncState>,
    initial_device_filter: Option<String>,
    effect_override: Option<u32>,
    sdk_dll: Option<&Path>,
) -> Result<(), String> {
    let conflicts = crate::autostart::detect_conflicting_processes();
    if !conflicts.is_empty() {
        logging::log_info(&format!(
            "Hinweis: Parallel laufende RGB-Prozesse erkannt ({}) – diese können GPU/RAM-Farben überschreiben, bis sie beendet sind.",
            conflicts.join(", ")
        ));
    }
    let com = ComSession::new()?;
    let ram_devices = com.enumerate_devices()?;
    if ram_devices.is_empty() {
        logging::log_info("Keine ENE DRAM RGB-Geräte gefunden.");
    }

    let total_ram_leds: usize = ram_devices.iter().map(|d| d.led_count()).sum();
    let dimm_led_counts: Vec<usize> = ram_devices.iter().map(|d| d.led_count()).collect();
    let ram_effects: Vec<u32> = ram_devices
        .iter()
        .map(|d| {
            effect_override.unwrap_or_else(|| {
                d.capability
                    .as_ref()
                    .map(|c| c.pick_direct_effect_id())
                    .unwrap_or(0)
            })
        })
        .collect();
    let ram_rainbow_effects: Vec<Option<u32>> = ram_devices
        .iter()
        .map(|d| {
            if effect_override.is_some() {
                None
            } else {
                d.capability.as_ref().and_then(|c| c.pick_rainbow_effect_id())
            }
        })
        .collect();
    let ram_supports_hw_rainbow =
        !ram_devices.is_empty() && ram_rainbow_effects.iter().all(Option::is_some);

    logging::log_info(&format!(
        "ENE DRAM HAL bereit: {} Gerät(e), {} LEDs gesamt.",
        ram_devices.len(),
        total_ram_leds
    ));

    let initial_settings = read_settings(&shared);
    let gpu_writer = init_msi_gpus(&shared, initial_settings.gpu_fps);
    let mut last_gpu_fps = initial_settings.gpu_fps;
    if ram_devices.is_empty() && gpu_writer.is_none() {
        return Err("Weder ENE DRAM RGB-Geräte noch eine MSI V2 GPU gefunden".to_string());
    }

    if let Some(filter) = initial_device_filter {
        if let Ok(mut s) = shared.settings.lock() {
            s.device_filter = Some(filter);
        }
        shared.bump_settings_version();
    }

    let mut cached_settings = read_settings(&shared);
    let mut cached_settings_ver = shared.settings_version.load(Ordering::Acquire);
    let mut client = IcueClient::load(sdk_dll)?;
    let mut last_ram_frame: Option<Vec<(u8, u8, u8)>> = None;
    let mut last_gpu_color: Option<(u8, u8, u8)> = None;
    let mut ram_is_off = false;
    let mut gpu_is_off = false;
    let mut rainbow_detector = RainbowDetector::new();

    if cached_settings.off_when_disabled {
        if !cached_settings.sync_ram {
            apply_ram_off(&ram_devices, &ram_effects, &mut last_ram_frame, &mut ram_is_off);
        }
        if !cached_settings.sync_gpu {
            apply_gpu_off(gpu_writer.as_ref(), &mut last_gpu_color, &mut gpu_is_off, false);
        }
    }

    while shared.running.load(Ordering::Relaxed) {
        shared.set_status("Verbinde mit iCUE...");
        let (state, _) = client.connect(Duration::from_secs(3))?;
        if state != CorsairSessionState::Connected {
            let cur_ver = shared.settings_version.load(Ordering::Acquire);
            if cur_ver != cached_settings_ver {
                cached_settings = read_settings(&shared);
                cached_settings_ver = cur_ver;
            }
            if cached_settings.off_when_disabled {
                if !ram_is_off {
                    apply_ram_off(&ram_devices, &ram_effects, &mut last_ram_frame, &mut ram_is_off);
                }
                if !gpu_is_off {
                    apply_gpu_off(gpu_writer.as_ref(), &mut last_gpu_color, &mut gpu_is_off, false);
                }
            }
            rainbow_detector.reset();
            let msg = format!("Warte auf iCUE ({})", state.describe());
            shared.set_status(&msg);
            logging::log_info(&msg);
            for _ in 0..25 {
                if !shared.running.load(Ordering::Relaxed) {
                    break;
                }
                thread::sleep(Duration::from_millis(200));
            }
            continue;
        }

        let devices = client.list_devices()?;
        shared.set_available_devices(
            devices
                .iter()
                .filter(|d| d.led_count > 0)
                .map(|d| (d.model.clone(), d.led_count))
                .collect(),
        );

        let cur_ver = shared.settings_version.load(Ordering::Acquire);
        if cur_ver != cached_settings_ver {
            cached_settings = read_settings(&shared);
            cached_settings_ver = cur_ver;
        }
        let desired_filter = cached_settings.device_filter.as_deref();

        let Some(src) = pick_source_device(&devices, desired_filter) else {
            shared.set_status("Kein Corsair-RGB-Gerät in iCUE gefunden");
            thread::sleep(Duration::from_secs(2));
            continue;
        };

        let positions = client.get_led_positions_sorted(&src)?;
        let led_ids: Vec<u32> = positions.iter().map(|p| p.id).collect();
        if led_ids.is_empty() {
            shared.set_status(format!("Gerät '{}' hat keine lesbaren LEDs", src.model));
            thread::sleep(Duration::from_secs(2));
            continue;
        }

        shared.set_active_device(&src.model);
        logging::log_info(&format!(
            "Verbunden mit iCUE-Quellgerät '{}' ({}, {} LEDs).",
            src.model,
            src.type_name(),
            led_ids.len()
        ));
        shared.set_status(format!("Sync: {}", src.model));
        last_ram_frame = None;
        last_gpu_color = None;
        rainbow_detector.reset();
        let mut last_rainbow_state = RainbowState::Inactive;
        let mut consecutive_black_polls: u8 = 0;
        let mut ram_hw_rainbow_active = false;
        let mut ram_hw_sync_epoch = Instant::now();
        let mut last_ram_hw_resync = Instant::now();
        let mut ram_sw_rainbow_logged = false;
        let mut ram_sw_rainbow_epoch = Instant::now();
        let mut ram_sw_perf_start: Option<Instant> = None;
        let mut ram_sw_perf_frames: u32 = 0;
        let mut ram_sw_perf_write_us: u64 = 0;
        let mut ram_sw_perf_logged = false;
        let mut high_res_timer: Option<HighResTimerGuard> = None;
        let mut last_icue_poll: Option<Instant> = None;
        let mut last_fullscreen_check = Instant::now() - Duration::from_secs(2);
        let mut fullscreen_active = false;
        let mut last_game_mode_hw_forced = false;
        let mut next_frame_deadline = Instant::now();
        let mut icue_raw_colors: Vec<CorsairLedColor> = led_ids
            .iter()
            .map(|&id| CorsairLedColor {
                id,
                r: 0,
                g: 0,
                b: 0,
                a: 255,
            })
            .collect();
        let mut cached_src_colors: Vec<(u8, u8, u8)> = Vec::with_capacity(led_ids.len());
        let mut mapped_buf: Vec<(u8, u8, u8)> = Vec::with_capacity(total_ram_leds);
        let mut last_device_list_refresh = Instant::now();
        let mut active_hw_effect: Option<(GpuHardwareEffect, GpuEffectSpeed, u8, bool)> = None;

        while shared.running.load(Ordering::Relaxed) {
            if client.current_state() != CorsairSessionState::Connected {
                break;
            }
            if shared.take_device_switch_requested() {
                logging::log_info("Quellgerät im Tray umgeschaltet – verbinde neu...");
                rainbow_detector.reset();
                break;
            }
            if shared.take_force_refresh() {
                logging::log_info("System-Wake/Refresh erkannt – sende aktuellen RGB-Frame erneut.");
                last_ram_frame = None;
                last_gpu_color = None;
                ram_is_off = false;
                ram_hw_rainbow_active = false;
                last_ram_hw_resync = Instant::now();
                ram_sw_rainbow_logged = false;
                ram_sw_perf_start = None;
                ram_sw_perf_frames = 0;
                ram_sw_perf_write_us = 0;
                ram_sw_perf_logged = false;
                ram_sw_rainbow_epoch = Instant::now();
                last_icue_poll = None;
                next_frame_deadline = Instant::now();
                gpu_is_off = false;
                rainbow_detector.reset();
                last_rainbow_state = RainbowState::Inactive;
                consecutive_black_polls = 0;
                active_hw_effect = None;
                if let Some(writer) = &gpu_writer {
                    writer.request_reinit();
                }
            }
            if shared.take_ram_refresh_requested() {
                // RAM-only refresh/resync: never reset `rainbow_detector` or touch the GPU.
                last_ram_frame = None;
                ram_is_off = false;
                ram_hw_rainbow_active = false;
                last_ram_hw_resync = Instant::now();
                ram_sw_rainbow_logged = false;
                ram_sw_perf_start = None;
                ram_sw_perf_frames = 0;
                ram_sw_perf_write_us = 0;
                ram_sw_perf_logged = false;
                ram_sw_rainbow_epoch = Instant::now();
            }

            let cur_ver = shared.settings_version.load(Ordering::Acquire);
            if cur_ver != cached_settings_ver {
                cached_settings = read_settings(&shared);
                cached_settings_ver = cur_ver;
            }
            let settings = &cached_settings;

            if shared.take_save_gpu_off_requested() {
                if let Some(writer) = &gpu_writer {
                    writer.save_off_to_flash();
                    last_gpu_color = None;
                    active_hw_effect = None;
                    if settings.sync_gpu && !shared.is_effectively_paused() {
                        writer.request_reinit();
                    } else {
                        gpu_is_off = true;
                    }
                }
            }

            if settings.gpu_fps != last_gpu_fps {
                if let Some(writer) = &gpu_writer {
                    writer.set_fps(settings.gpu_fps);
                }
                last_gpu_fps = settings.gpu_fps;
            }

            // Refresh available iCUE devices on Tray menu open or every 60s
            if shared.take_device_list_refresh_requested()
                || last_device_list_refresh.elapsed() >= Duration::from_secs(60)
            {
                last_device_list_refresh = Instant::now();
                if let Ok(devs) = client.list_devices() {
                    shared.set_available_devices(
                        devs.into_iter()
                            .filter(|d| d.led_count > 0)
                            .map(|d| (d.model, d.led_count))
                            .collect(),
                    );
                }
            }

            let tick_start = Instant::now();
            if settings.game_mode_hw_rainbow {
                if last_fullscreen_check.elapsed() >= Duration::from_secs(1) {
                    last_fullscreen_check = tick_start;
                    fullscreen_active = is_fullscreen_app_active();
                }
            } else {
                fullscreen_active = false;
            }
            let force_hw_rainbow_for_game = settings.game_mode_hw_rainbow
                && fullscreen_active
                && ram_supports_hw_rainbow;
            if force_hw_rainbow_for_game != last_game_mode_hw_forced {
                last_game_mode_hw_forced = force_hw_rainbow_for_game;
                if settings.mode == MappingMode::RainbowBar && settings.ram_sync_dimms {
                    if force_hw_rainbow_for_game {
                        logging::log_info(
                            "Vollbild-/Game-Modus erkannt – schalte RAM-Laufleiste auf Hardware-Rainbow (0 % CPU).",
                        );
                    } else {
                        logging::log_info(
                            "Vollbild-/Game-Modus beendet – schalte RAM-Laufleiste zurück auf Synchron-Modus.",
                        );
                    }
                }
            }
            let effective_sw_dimm_sync = settings.ram_sync_dimms && !force_hw_rainbow_for_game;

            let paused = shared.is_effectively_paused();
            let ram_action = decide_target_action(
                settings.sync_ram && !ram_devices.is_empty() && total_ram_leds > 0,
                paused,
                settings.off_when_disabled,
                ram_is_off,
            );
            let gpu_action = decide_target_action(
                settings.sync_gpu && gpu_writer.is_some(),
                paused,
                settings.off_when_disabled,
                gpu_is_off,
            );

            let icue_is_rainbow = matches!(last_rainbow_state, RainbowState::Active { .. });
            let icue_period = Duration::from_secs_f64(1.0 / settings.fps.clamp(1, 60) as f64);
            let loop_fps = effective_loop_fps(
                settings.fps,
                ram_action == TargetAction::Sync,
                settings.mode,
                settings.brightness,
                effective_sw_dimm_sync,
                icue_is_rainbow,
                settings.ram_rainbow_fps,
            );
            let want_high_res = ram_action == TargetAction::Sync
                && settings.mode == MappingMode::RainbowBar
                && settings.brightness > 0
                && effective_sw_dimm_sync
                && icue_is_rainbow;
            let target_timer_ms = desired_timer_period_ms(want_high_res, loop_fps);
            if high_res_timer.as_ref().map(|g| g.period_ms) != target_timer_ms {
                high_res_timer = None;
                if let Some(ms) = target_timer_ms {
                    high_res_timer = HighResTimerGuard::acquire(ms);
                }
            }
            let frame_period = Duration::from_secs_f64(1.0 / loop_fps as f64);

            if ram_action == TargetAction::TurnOff {
                apply_ram_off(&ram_devices, &ram_effects, &mut last_ram_frame, &mut ram_is_off);
                ram_hw_rainbow_active = false;
                ram_sw_rainbow_logged = false;
                ram_sw_perf_start = None;
                ram_sw_perf_frames = 0;
                ram_sw_perf_write_us = 0;
                ram_sw_perf_logged = false;
                consecutive_black_polls = 0;
            }
            if gpu_action == TargetAction::TurnOff {
                apply_gpu_off(gpu_writer.as_ref(), &mut last_gpu_color, &mut gpu_is_off, false);
                active_hw_effect = None;
            }
            if ram_action != TargetAction::Sync && gpu_action != TargetAction::Sync {
                rainbow_detector.reset();
                last_rainbow_state = RainbowState::Inactive;
            }

            if ram_action == TargetAction::Idle && gpu_action == TargetAction::Idle {
                high_res_timer = None;
                thread::sleep(Duration::from_millis(250));
                next_frame_deadline = Instant::now();
                continue;
            }

            if ram_action == TargetAction::Sync || gpu_action == TargetAction::Sync {
                let mut icue_polled_now = false;
                let poll_every_tick = loop_fps <= settings.fps.clamp(1, 60);
                let poll_threshold = icue_period.saturating_sub(Duration::from_millis(5));
                if poll_every_tick
                    || last_icue_poll.map_or(true, |t| {
                        tick_start.saturating_duration_since(t) >= poll_threshold
                    })
                {
                    match client.get_led_colors_into(
                        &src,
                        &mut icue_raw_colors,
                        &mut cached_src_colors,
                    ) {
                        Ok(()) => {
                            last_icue_poll = Some(tick_start);
                            icue_polled_now = true;
                        }
                        Err(CorsairError::NotConnected) | Err(CorsairError::DeviceNotFound) => {
                            break;
                        }
                        Err(e) => {
                            logging::log_error(&format!("iCUE-Lesefehler: {}", e.describe()));
                            thread::sleep(Duration::from_millis(500));
                        }
                    }
                }

                if !cached_src_colors.is_empty() {
                    if icue_polled_now {
                        if cached_src_colors.iter().all(|&c| c == (0, 0, 0)) {
                            consecutive_black_polls = consecutive_black_polls.saturating_add(1);
                        } else {
                            consecutive_black_polls = 0;
                        }
                        last_rainbow_state = cached_src_colors
                            .first()
                            .map(|&raw| rainbow_detector.observe(tick_start, raw))
                            .unwrap_or(RainbowState::Inactive);
                    }
                    let icue_is_rainbow = matches!(last_rainbow_state, RainbowState::Active { .. });

                    if ram_action == TargetAction::Sync {
                        let src_black_debounced = consecutive_black_polls >= 2;

                        if should_use_ram_hw_rainbow(
                            settings.mode,
                            settings.brightness,
                            src_black_debounced,
                            ram_supports_hw_rainbow,
                            effective_sw_dimm_sync,
                            icue_is_rainbow,
                        ) {
                            ram_sw_rainbow_logged = false;
                            if !ram_hw_rainbow_active {
                                let mut all_ok = true;
                                let mut first_eff_id = 0u32;
                                for (idx, (dev, hw_opt)) in ram_devices
                                    .iter()
                                    .zip(ram_rainbow_effects.iter())
                                    .enumerate()
                                {
                                    if let Some(hw_eff_id) = *hw_opt {
                                        if idx == 0 {
                                            first_eff_id = hw_eff_id;
                                        }
                                        if let Err(e) = dev.set_hardware_rainbow(hw_eff_id, 0, 0) {
                                            logging::log_error(&format!(
                                                "RAM Hardware-Regenbogen-Fehler (DIMM {}): {e}",
                                                dev.index
                                            ));
                                            all_ok = false;
                                        }
                                    }
                                }
                                if all_ok {
                                    ram_hw_sync_epoch = Instant::now();
                                    last_ram_hw_resync = ram_hw_sync_epoch;
                                    logging::log_info(&format!(
                                        "RAM Hardware-Regenbogen-Laufleiste aktiviert (Effect 0x{:02X}, {} DIMM(s){}, Auto-Resync: {})",
                                        first_eff_id,
                                        ram_devices.len(),
                                        if force_hw_rainbow_for_game {
                                            " – Game-Modus"
                                        } else {
                                            " – MCU-Modus"
                                        },
                                        if settings.ram_hw_resync_secs == 0 {
                                            "aus".to_string()
                                        } else {
                                            format!("alle {} s", settings.ram_hw_resync_secs)
                                        }
                                    ));
                                    ram_hw_rainbow_active = true;
                                    last_ram_frame = None;
                                    ram_is_off = false;
                                }
                            } else if ram_devices.len() > 1
                                && settings.ram_hw_resync_secs > 0
                                && last_ram_hw_resync.elapsed()
                                    >= Duration::from_secs(settings.ram_hw_resync_secs as u64)
                            {
                                let tick = valid_ene_sync_tick(
                                    ram_hw_sync_epoch.elapsed().as_millis() as u64,
                                );
                                for (dev, hw_opt) in
                                    ram_devices.iter().zip(ram_rainbow_effects.iter())
                                {
                                    if let Some(hw_eff_id) = *hw_opt {
                                        if let Err(e) = dev.synchronize(hw_eff_id, tick) {
                                            logging::log_error(&format!(
                                                "RAM Hardware Auto-Resync Fehler (DIMM {}): {e}",
                                                dev.index
                                            ));
                                        }
                                    }
                                }
                                last_ram_hw_resync = Instant::now();
                            }
                        } else {
                            let use_sw_rainbow_bar = should_use_ram_sw_rainbow_bar(
                                settings.mode,
                                settings.brightness,
                                src_black_debounced,
                                effective_sw_dimm_sync,
                                icue_is_rainbow,
                            ) || (settings.mode == MappingMode::RainbowBar
                                && settings.brightness > 0
                                && !src_black_debounced
                                && icue_is_rainbow);

                            mapped_buf.clear();
                            if use_sw_rainbow_bar {
                                if ram_hw_rainbow_active {
                                    ram_hw_rainbow_active = false;
                                    last_ram_frame = None;
                                }
                                if !ram_sw_rainbow_logged {
                                    ram_sw_rainbow_epoch = tick_start;
                                    ram_sw_perf_start = Some(tick_start);
                                    ram_sw_perf_frames = 0;
                                    ram_sw_perf_write_us = 0;
                                    ram_sw_perf_logged = false;
                                    let target_fps = settings
                                        .ram_rainbow_fps
                                        .clamp(15, 60)
                                        .max(settings.fps.clamp(1, 60));
                                    logging::log_info(&format!(
                                        "RAM Synchron-Regenbogen-Laufleiste aktiviert (Quarz-Takt, Ziel {} FPS, {} DIMM(s) exakt taktsynchron – kein Drift)",
                                        target_fps,
                                        ram_devices.len()
                                    ));
                                    ram_sw_rainbow_logged = true;
                                }
                                let phase_deg = rainbow_bar_phase_deg(
                                    ram_sw_rainbow_epoch.elapsed().as_secs_f32(),
                                );
                                if settings.ram_sync_dimms {
                                    for dev in &ram_devices {
                                        render_rainbow_bar_into(
                                            dev.led_count(),
                                            phase_deg,
                                            settings.brightness,
                                            &mut mapped_buf,
                                        );
                                    }
                                } else {
                                    render_rainbow_bar_into(
                                        total_ram_leds,
                                        phase_deg,
                                        settings.brightness,
                                        &mut mapped_buf,
                                    );
                                }
                            } else {
                                if ram_hw_rainbow_active || ram_sw_rainbow_logged {
                                    ram_hw_rainbow_active = false;
                                    ram_sw_rainbow_logged = false;
                                    last_ram_frame = None;
                                    if settings.mode == MappingMode::RainbowBar {
                                        logging::log_info(
                                            "RAM wechselt zurück zu Live-Sync (iCUE-Profil ohne Regenbogen-Effekt).",
                                        );
                                    } else {
                                        logging::log_info(
                                            "RAM wechselt zurück zu Live-Sync (Manual-Modus).",
                                        );
                                    }
                                }
                                let live_mode = if settings.mode == MappingMode::RainbowBar {
                                    MappingMode::Gradient
                                } else {
                                    settings.mode
                                };
                                mapped_buf.extend(map_ram_frame(
                                    &cached_src_colors,
                                    &dimm_led_counts,
                                    live_mode,
                                    settings.brightness,
                                    settings.ram_sync_dimms,
                                ));
                            }

                            if should_send(last_ram_frame.as_deref(), &mapped_buf) {
                                let write_start = Instant::now();
                                let mut offset = 0usize;
                                for (dev, &eff_id) in ram_devices.iter().zip(ram_effects.iter()) {
                                    let cnt = dev.led_count();
                                    if let Err(e) =
                                        dev.set_colors(eff_id, &mapped_buf[offset..offset + cnt])
                                    {
                                        logging::log_error(&format!(
                                            "RAM-Write-Fehler (DIMM {}): {e}",
                                            dev.index
                                        ));
                                    }
                                    offset += cnt;
                                }
                                let write_elapsed_us = write_start.elapsed().as_micros() as u64;
                                if ram_sw_rainbow_logged && !ram_sw_perf_logged {
                                    ram_sw_perf_frames = ram_sw_perf_frames.saturating_add(1);
                                    ram_sw_perf_write_us =
                                        ram_sw_perf_write_us.saturating_add(write_elapsed_us);
                                    if let Some(p_start) = ram_sw_perf_start {
                                        let window = p_start.elapsed();
                                        if window >= Duration::from_millis(1500)
                                            && ram_sw_perf_frames >= 5
                                        {
                                            let eff_fps = ram_sw_perf_frames as f64
                                                / window.as_secs_f64().max(0.001);
                                            let avg_ms = (ram_sw_perf_write_us as f64
                                                / ram_sw_perf_frames as f64)
                                                / 1000.0;
                                            logging::log_info(&format!(
                                                "RAM Synchron-Regenbogen-Laufleiste Messwert: {:.1} FPS effektiv (SMBus Ø {:.2} ms für {} DIMM(s))",
                                                eff_fps,
                                                avg_ms,
                                                ram_devices.len()
                                            ));
                                            ram_sw_perf_logged = true;
                                        }
                                    }
                                }
                                match &mut last_ram_frame {
                                    Some(prev) => prev.clone_from(&mapped_buf),
                                    None => last_ram_frame = Some(mapped_buf.clone()),
                                }
                            }
                            ram_is_off = false;
                        }
                    }

                    if icue_polled_now && gpu_action == TargetAction::Sync {
                        if let Some(writer) = &gpu_writer {
                            let (det_speed, det_rev) = match last_rainbow_state {
                                RainbowState::Active {
                                    speed,
                                    reverse_direction,
                                } => (Some(speed), reverse_direction),
                                RainbowState::Inactive => (None, false),
                            };
                            let hw_bright = quantize_hw_brightness(settings.brightness);
                            let desired_hw = if hw_bright == 0 {
                                None
                            } else {
                                match settings.gpu_mode {
                                    GpuSyncMode::HardwareRainbow => Some((
                                        GpuHardwareEffect::Rainbow,
                                        pick_hw_speed(settings.gpu_speed, det_speed),
                                        hw_bright,
                                        det_rev,
                                    )),
                                    GpuSyncMode::HardwareMagic => Some((
                                        GpuHardwareEffect::Magic,
                                        pick_hw_speed(settings.gpu_speed, det_speed),
                                        hw_bright,
                                        false,
                                    )),
                                    GpuSyncMode::Auto => {
                                        if let RainbowState::Active {
                                            speed,
                                            reverse_direction,
                                        } = last_rainbow_state
                                        {
                                            Some((
                                                GpuHardwareEffect::Rainbow,
                                                pick_hw_speed(settings.gpu_speed, Some(speed)),
                                                hw_bright,
                                                reverse_direction,
                                            ))
                                        } else {
                                            None
                                        }
                                    }
                                    GpuSyncMode::Live => None,
                                }
                            };

                            if let Some(hw) = desired_hw {
                                if active_hw_effect != Some(hw) {
                                    writer.send_hardware_effect(hw.0, hw.1, hw.2, hw.3);
                                    active_hw_effect = Some(hw);
                                    last_gpu_color = None;
                                    gpu_is_off = false;
                                    logging::log_info(&format!(
                                        "MSI GPU Hardware-Modus aktiviert: {:?}, Tempo={}, Helligkeit={}% (flüssiger MCU-Modus)",
                                        hw.0,
                                        hw.1.label(),
                                        hw.2
                                    ));
                                }
                            } else {
                                if active_hw_effect.is_some() || gpu_is_off {
                                    if active_hw_effect.is_some() {
                                        logging::log_info(
                                            "MSI GPU wechselt zurück zu Live-Static-Sync.",
                                        );
                                    }
                                    active_hw_effect = None;
                                    last_gpu_color = None;
                                    writer.request_reinit();
                                    gpu_is_off = false;
                                }
                                if let Some(&gpu_rgb) = map_colors(
                                    &cached_src_colors,
                                    1,
                                    MappingMode::Average,
                                    settings.brightness,
                                )
                                .first()
                                {
                                    if gpu_color_changed(
                                        last_gpu_color,
                                        gpu_rgb,
                                        GPU_DEADBAND_THRESHOLD,
                                    ) {
                                        writer.send(gpu_rgb);
                                        last_gpu_color = Some(gpu_rgb);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            next_frame_deadline += frame_period;
            let now = Instant::now();
            if next_frame_deadline <= now {
                if now.saturating_duration_since(next_frame_deadline) > frame_period {
                    next_frame_deadline = now;
                }
            } else {
                let sleep_dur = next_frame_deadline - now;
                if !sleep_dur.is_zero() {
                    thread::sleep(sleep_dur);
                }
            }
        }
    }

    if read_settings(&shared).off_when_disabled {
        apply_ram_off(&ram_devices, &ram_effects, &mut last_ram_frame, &mut ram_is_off);
        apply_gpu_off(gpu_writer.as_ref(), &mut last_gpu_color, &mut gpu_is_off, true);
    }

    Ok(())
}

/// Persists tray-changed settings into `config.toml` if a writable config path is available.
pub fn persist_settings(config_path: &Path, settings: &SyncRuntimeSettings) {
    let mut cfg = BridgeConfig::load_or_default(config_path);
    cfg.device = settings.device_filter.clone();
    cfg.mode = settings.mode;
    cfg.brightness = settings.brightness;
    cfg.fps = settings.fps;
    cfg.ram_rainbow_fps = settings.ram_rainbow_fps;
    cfg.gpu_fps = settings.gpu_fps;
    cfg.gpu_mode = settings.gpu_mode;
    cfg.gpu_speed = settings.gpu_speed;
    cfg.sync_ram = settings.sync_ram;
    cfg.ram_sync_dimms = settings.ram_sync_dimms;
    cfg.ram_hw_resync_secs = settings.ram_hw_resync_secs;
    cfg.game_mode_hw_rainbow = settings.game_mode_hw_rainbow;
    cfg.sync_gpu = settings.sync_gpu;
    cfg.off_when_disabled = settings.off_when_disabled;
    if let Err(e) = cfg.save(config_path) {
        logging::log_error(&format!("Konnte Konfiguration nicht speichern: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icue_sdk::CORSAIR_STRING_SIZE_M;

    fn make_dev(model: &str, leds: usize) -> IcueDevice {
        IcueDevice {
            device_type: 0x0020,
            id_raw: [0; CORSAIR_STRING_SIZE_M],
            id: format!("id-{model}"),
            serial: String::new(),
            model: model.to_string(),
            led_count: leds,
            channel_count: 1,
        }
    }

    #[test]
    fn pick_source_device_prefers_highest_led_count_when_unfiltered() {
        let devs = vec![
            make_dev("H115i PRO", 1),
            make_dev("Commander CORE XT", 40),
            make_dev("Dummy", 0),
        ];
        let picked = pick_source_device(&devs, None).unwrap();
        assert_eq!(picked.model, "Commander CORE XT");
    }

    #[test]
    fn pick_source_device_respects_substring_filter() {
        let devs = vec![make_dev("H115i PRO", 1), make_dev("Commander CORE XT", 40)];
        let picked = pick_source_device(&devs, Some("h115")).unwrap();
        assert_eq!(picked.model, "H115i PRO");
    }

    #[test]
    fn gpu_deadband_suppresses_tiny_jitter_but_passes_boundaries() {
        assert!(gpu_color_changed(None, (10, 20, 30), 3));
        assert!(!gpu_color_changed(Some((10, 20, 30)), (10, 20, 30), 3));
        assert!(!gpu_color_changed(Some((10, 20, 30)), (11, 21, 32), 3));
        assert!(gpu_color_changed(Some((10, 20, 30)), (13, 20, 30), 3));
        assert!(gpu_color_changed(Some((1, 2, 2)), (0, 0, 0), 3));
        assert!(gpu_color_changed(Some((254, 254, 255)), (255, 255, 255), 3));

        assert!(!gpu_color_changed(Some((10, 20, 30)), (10, 20, 30), 1));
        assert!(gpu_color_changed(Some((10, 20, 30)), (11, 20, 30), 1));
    }

    #[test]
    fn gpu_interval_from_fps_clamps_and_computes_ms() {
        assert_eq!(gpu_interval_from_fps(0), Duration::from_millis(1000));
        assert_eq!(gpu_interval_from_fps(5), Duration::from_millis(200));
        assert_eq!(gpu_interval_from_fps(7), Duration::from_millis(142));
        assert_eq!(gpu_interval_from_fps(10), Duration::from_millis(100));
        assert_eq!(gpu_interval_from_fps(15), Duration::from_millis(66));
        assert_eq!(gpu_interval_from_fps(60), Duration::from_millis(33));
    }

    #[test]
    fn decide_target_action_turns_off_once_when_disabled() {
        assert_eq!(
            decide_target_action(true, false, true, false),
            TargetAction::Sync
        );
        assert_eq!(
            decide_target_action(false, false, true, false),
            TargetAction::TurnOff
        );
        assert_eq!(
            decide_target_action(false, false, true, true),
            TargetAction::Idle
        );
        assert_eq!(
            decide_target_action(true, true, true, false),
            TargetAction::TurnOff
        );
        assert_eq!(
            decide_target_action(false, false, false, false),
            TargetAction::Idle
        );
    }

    fn hsv_to_rgb_test(h_deg: f32, s: f32, v: f32) -> (u8, u8, u8) {
        let c = v * s;
        let x = c * (1.0 - (((h_deg / 60.0).rem_euclid(2.0)) - 1.0).abs());
        let m = v - c;
        let (r1, g1, b1) = match (h_deg.rem_euclid(360.0) / 60.0) as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        (
            ((r1 + m) * 255.0).round() as u8,
            ((g1 + m) * 255.0).round() as u8,
            ((b1 + m) * 255.0).round() as u8,
        )
    }

    #[test]
    fn rgb_to_hsv_identifies_primaries() {
        let (hr, sr, vr) = rgb_to_hsv(255, 0, 0);
        assert!(hr.abs() < 1.0 && sr > 0.99 && vr > 0.99);
        let (hg, _, _) = rgb_to_hsv(0, 255, 0);
        assert!((hg - 120.0).abs() < 1.0);
        let (hb, _, _) = rgb_to_hsv(0, 0, 255);
        assert!((hb - 240.0).abs() < 1.0);
    }

    #[test]
    fn rainbow_detector_activates_on_hue_sweep_and_exits_on_static_or_black() {
        let mut det = RainbowDetector::new();
        let t0 = Instant::now();
        let mut last_state = RainbowState::Inactive;
        // 60 deg/sec full multi-sector sweep over 4.0s at 15 Hz (240 deg total) -> Mid speed
        for i in 0..61 {
            let t = t0 + Duration::from_millis(i * 67);
            let hue = (i as f32 * 4.0).rem_euclid(360.0);
            last_state = det.observe(t, hsv_to_rgb_test(hue, 1.0, 1.0));
        }
        assert_eq!(
            last_state,
            RainbowState::Active {
                speed: GpuEffectSpeed::Mid,
                reverse_direction: false,
            }
        );

        // Hold static color -> returns to Inactive
        let t_hold = t0 + Duration::from_millis(61 * 67);
        for i in 0..15 {
            let t = t_hold + Duration::from_millis(i * 67);
            last_state = det.observe(t, (0, 128, 255));
        }
        assert_eq!(last_state, RainbowState::Inactive);

        // Fresh reverse sweep (-100 deg/sec over 2.5s = -250 deg) -> Fast speed, then black exit
        det.reset();
        for i in 0..38 {
            let t = t0 + Duration::from_millis(i * 67);
            let hue = (360.0 - i as f32 * 6.7).rem_euclid(360.0);
            last_state = det.observe(t, hsv_to_rgb_test(hue, 1.0, 1.0));
        }
        assert_eq!(
            last_state,
            RainbowState::Active {
                speed: GpuEffectSpeed::Fast,
                reverse_direction: true,
            }
        );
        let tb = t0 + Duration::from_millis(38 * 67);
        det.observe(tb, (0, 0, 0));
        last_state = det.observe(tb + Duration::from_millis(100), (0, 0, 0));
        assert_eq!(last_state, RainbowState::Inactive);
    }

    #[test]
    fn rainbow_detector_exits_on_single_color_breathing() {
        let mut det = RainbowDetector::new();
        let t0 = Instant::now();
        let mut last_state = RainbowState::Inactive;
        for i in 0..61 {
            let t = t0 + Duration::from_millis(i * 67);
            let hue = (i as f32 * 4.0).rem_euclid(360.0);
            last_state = det.observe(t, hsv_to_rgb_test(hue, 1.0, 1.0));
        }
        assert!(matches!(last_state, RainbowState::Active { .. }));

        // Pulse pure blue across different brightness levels for >2s (hue unchanged) -> Inactive
        let t_pulse = t0 + Duration::from_millis(61 * 67);
        for i in 0..36 {
            let t = t_pulse + Duration::from_millis(i * 67);
            let val = 0.20 + 0.80 * ((i % 10) as f32 / 9.0);
            last_state = det.observe(t, hsv_to_rgb_test(240.0, 1.0, val));
        }
        assert_eq!(last_state, RainbowState::Inactive);
    }

    #[test]
    fn rainbow_detector_rejects_two_color_shifts_and_limited_gradients() {
        let scenarios: [(&str, f32, f32, usize); 4] = [
            // Ping-pong arcs across limited hue ranges (never spanning a full multi-sector cycle)
            ("Desktop Green", 70.0, 165.0, 150),
            ("Cobalt", 185.0, 245.0, 150),
            ("SuperHot", 0.0, 45.0, 150),
            ("Cyberpunk ping-pong", 305.0, 55.0 + 360.0, 150),
        ];

        for (label, h_min, h_max, ticks) in scenarios {
            let mut det = RainbowDetector::new();
            let t0 = Instant::now();
            for i in 0..ticks {
                // Oscillate back and forth over 30 ticks (~2s half-period)
                let phase = (i % 60) as f32 / 30.0;
                let frac = if phase <= 1.0 { phase } else { 2.0 - phase };
                let hue = (h_min + (h_max - h_min) * frac).rem_euclid(360.0);
                let state = det.observe(
                    t0 + Duration::from_millis(i as u64 * 67),
                    hsv_to_rgb_test(hue, 1.0, 1.0),
                );
                assert_eq!(
                    state,
                    RainbowState::Inactive,
                    "scenario '{label}' falsely activated Rainbow at tick {i} (hue={hue:.1})"
                );
            }
        }
    }

    #[test]
    fn rainbow_detector_activates_after_static_to_rainbow_jump_and_exits_on_jump() {
        let mut det = RainbowDetector::new();
        let t0 = Instant::now();
        // Start on static Blue (240 deg) for 1.5s
        for i in 0..22 {
            let state = det.observe(t0 + Duration::from_millis(i * 67), hsv_to_rgb_test(240.0, 1.0, 1.0));
            assert_eq!(state, RainbowState::Inactive);
        }

        // Jump to Red (0 deg) and sweep at ~110 deg/sec -> activates within ~2.3s
        let t_sw = t0 + Duration::from_millis(22 * 67);
        let mut state = RainbowState::Inactive;
        for i in 0..36 {
            let hue = (i as f32 * 7.3).rem_euclid(360.0);
            state = det.observe(
                t_sw + Duration::from_millis(i * 67),
                hsv_to_rgb_test(hue, 1.0, 1.0),
            );
        }
        assert!(matches!(
            state,
            RainbowState::Active {
                speed: GpuEffectSpeed::Fast,
                reverse_direction: false
            }
        ));

        // Sudden profile jump (>55 deg jump) to static Green (120 deg) -> immediate 1-poll exit!
        let next_hue = 120.0f32;
        let t_jump = t_sw + Duration::from_millis(36 * 67);
        let exited = det.observe(t_jump, hsv_to_rgb_test(next_hue, 1.0, 1.0));
        assert_eq!(exited, RainbowState::Inactive);
    }

    #[test]
    fn should_use_ram_hw_rainbow_handles_mode_black_and_capability() {
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            100,
            false,
            true,
            true,
            true
        ));
        assert!(should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            100,
            false,
            true,
            false,
            true
        ));
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            100,
            false,
            true,
            false,
            false
        ));
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            0,
            false,
            true,
            false,
            true
        ));
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            100,
            true,
            true,
            false,
            true
        ));
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::RainbowBar,
            100,
            false,
            false,
            false,
            true
        ));
        assert!(!should_use_ram_hw_rainbow(
            MappingMode::Gradient,
            100,
            false,
            true,
            false,
            true
        ));
    }

    #[test]
    fn quartz_rainbow_bar_uses_high_fps_and_wraps_phase() {
        assert!(should_use_ram_sw_rainbow_bar(
            MappingMode::RainbowBar,
            100,
            false,
            true,
            true
        ));
        assert!(!should_use_ram_sw_rainbow_bar(
            MappingMode::RainbowBar,
            100,
            false,
            true,
            false
        ));
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, true, true, 32),
            32
        );
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, true, true, 50),
            50
        );
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, true, false, 32),
            15
        );
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, false, true, 32),
            15
        );
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::Gradient, 100, true, true, 32),
            15
        );
        assert_eq!(desired_timer_period_ms(false, 50), None);
        assert_eq!(desired_timer_period_ms(true, 20), None);
        assert_eq!(desired_timer_period_ms(true, 24), None);
        assert_eq!(desired_timer_period_ms(true, 32), None);
        assert_eq!(desired_timer_period_ms(true, 40), Some(4));
        assert_eq!(desired_timer_period_ms(true, 50), Some(2));
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, true, true, 20),
            20
        );
        assert_eq!(
            effective_loop_fps(15, true, MappingMode::RainbowBar, 100, true, true, 24),
            24
        );
        assert!((rainbow_bar_phase_deg(0.0) - 0.0).abs() < 1e-3);
        assert!((rainbow_bar_phase_deg(1.5) - 180.0).abs() < 1e-3);
        assert!((rainbow_bar_phase_deg(3.0) - 0.0).abs() < 1e-3);
    }

    #[test]
    fn valid_ene_sync_tick_never_produces_zero_phase() {
        for raw in [0u64, 15, 29, 7650, 7679, 5000, 15300] {
            let safe = valid_ene_sync_tick(raw);
            assert_ne!(
                (safe / 30) % 255,
                0,
                "tick {raw} produced zero phase via {safe}"
            );
        }
    }

    #[test]
    fn map_ram_frame_mirrors_dimms_when_synced_and_spans_when_unsynced() {
        let src = vec![(255, 0, 0), (0, 255, 0), (0, 0, 255)];
        let dimms = [8usize, 8];

        let synced = map_ram_frame(&src, &dimms, MappingMode::Gradient, 100, true);
        assert_eq!(synced.len(), 16);
        assert_eq!(synced[..8], synced[8..16]);

        let spanned = map_ram_frame(&src, &dimms, MappingMode::Gradient, 100, false);
        assert_eq!(spanned.len(), 16);
        assert_ne!(spanned[..8], spanned[8..16]);
    }

    #[test]
    fn rainbow_detector_tolerates_brief_stall_in_forward_direction() {
        let mut det = RainbowDetector::new();
        let t0 = Instant::now();
        let mut t_ms = 0u64;
        let mut last = RainbowState::Inactive;
        // Fast rainbow at 180 deg/sec, 15 FPS (~67 ms steps) for 2 seconds -> activates
        for _ in 0..32 {
            let hue = ((t_ms as f32 / 1000.0) * 180.0).rem_euclid(360.0);
            let rgb = crate::mapper::hsv_to_rgb(hue, 1.0, 1.0);
            last = det.observe(t0 + Duration::from_millis(t_ms), rgb);
            t_ms += 67;
        }
        assert!(matches!(last, RainbowState::Active { .. }));

        // Simulate a 350 ms scheduler/SMBus pause (+63 deg forward jump)
        t_ms += 350;
        let hue = ((t_ms as f32 / 1000.0) * 180.0).rem_euclid(360.0);
        let rgb = crate::mapper::hsv_to_rgb(hue, 1.0, 1.0);
        last = det.observe(t0 + Duration::from_millis(t_ms), rgb);
        assert!(
            matches!(last, RainbowState::Active { .. }),
            "brief forward stall must not exit rainbow mode"
        );
    }
}
