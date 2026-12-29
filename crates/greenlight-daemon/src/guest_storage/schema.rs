// SPDX-License-Identifier: GPL-3.0-or-later
//! Persisted guest preference schema and sanitization (`$MZD_GUEST_DIR/settings.json`).

use greenlight_carplay::{CommanderHomeMapping, FavoritesMapping, NightModeOverride};
use greenlight_kodo::state::{
    KodoMaintenanceSchedules, MaintenanceScheduleSlot, RECENT_DRIVES_MAX, RecentDriveEntry,
};
use mzd_protocol::NightModePolicy;
use serde::{Deserialize, Serialize};

pub const DEFAULT_TIMEZONE: &str = "America/Chicago";
pub const CURRENT_SETTINGS_SCHEMA: u32 = 2;
pub const MAX_RADIO_PRESETS: usize = 12;
pub const MAX_CACHED_PAIRED_DEVICES: usize = 6;
pub const MAX_RECENT_DRIVES: usize = RECENT_DRIVES_MAX;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FmPreset {
    pub slot: u8,
    pub freq_khz: u32,
    pub label: String,
}

/// Compact persisted paired-phone summary stored strictly inside `$MZD_GUEST_DIR/settings.json`
/// so cold-boot Home Frame 1 immediately shows the known phone (`"Starting CarPlay…"` /
/// `"Connecting to …"`) instead of briefly flashing `"Pair Phone"` before BlueZ finishes loading.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CachedPairedDevice {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
}

pub(super) fn sanitize_cached_paired_devices(
    raw: &[CachedPairedDevice],
) -> Vec<CachedPairedDevice> {
    let mut out: Vec<CachedPairedDevice> =
        Vec::with_capacity(raw.len().min(MAX_CACHED_PAIRED_DEVICES));
    for dev in raw {
        let name: String = dev.name.trim().chars().take(48).collect();
        if name.is_empty() {
            continue;
        }
        let address: String = dev
            .address
            .trim()
            .chars()
            .take(32)
            .collect::<String>()
            .to_ascii_uppercase();
        let dup = out.iter().any(|existing| {
            if !address.is_empty() && !existing.address.is_empty() {
                existing.address.eq_ignore_ascii_case(&address)
            } else {
                existing.name.eq_ignore_ascii_case(&name)
            }
        });
        if dup {
            continue;
        }
        out.push(CachedPairedDevice { name, address });
        if out.len() >= MAX_CACHED_PAIRED_DEVICES {
            break;
        }
    }
    out
}

/// Compact persisted prior-drive fuel economy record stored in `$MZD_GUEST_DIR/settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PersistedRecentDrive {
    pub l_per_100km: f32,
    pub dist_km: f32,
    #[serde(default)]
    pub utc_day: u32,
}

impl PersistedRecentDrive {
    pub fn to_kodo(&self) -> RecentDriveEntry {
        RecentDriveEntry {
            l_per_100km: self.l_per_100km,
            dist_km: self.dist_km,
            utc_day: self.utc_day,
        }
    }
}

/// Persisted Mazda3 maintenance interval & reset baseline slot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PersistedMaintenanceSlot {
    pub enabled: bool,
    pub interval_km: u32,
    pub interval_months: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reset_odo_km: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reset_utc_day: Option<u32>,
}

impl Default for PersistedMaintenanceSlot {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_km: 8_047,
            interval_months: 6,
            last_reset_odo_km: None,
            last_reset_utc_day: None,
        }
    }
}

impl PersistedMaintenanceSlot {
    fn to_kodo(&self) -> MaintenanceScheduleSlot {
        MaintenanceScheduleSlot {
            enabled: self.enabled,
            interval_km: self.interval_km,
            interval_months: self.interval_months,
            last_reset_odo_km: self.last_reset_odo_km,
            last_reset_utc_day: self.last_reset_utc_day,
        }
    }

    fn from_kodo(slot: MaintenanceScheduleSlot) -> Self {
        Self {
            enabled: slot.enabled,
            interval_km: slot.interval_km,
            interval_months: slot.interval_months,
            last_reset_odo_km: slot.last_reset_odo_km,
            last_reset_utc_day: slot.last_reset_utc_day,
        }
    }
}

/// Persisted Mazda3 Concept C Maintenance schedule set (`Oil`, `Tires`, `Scheduled`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PersistedMaintenanceSchedules {
    pub oil_flexible: bool,
    #[serde(default)]
    pub oil_user_disabled: bool,
    pub oil: PersistedMaintenanceSlot,
    pub tires: PersistedMaintenanceSlot,
    pub scheduled: PersistedMaintenanceSlot,
}

impl Default for PersistedMaintenanceSchedules {
    fn default() -> Self {
        Self::from_kodo(KodoMaintenanceSchedules::default())
    }
}

impl PersistedMaintenanceSchedules {
    pub fn to_kodo(&self) -> KodoMaintenanceSchedules {
        let mut s = KodoMaintenanceSchedules {
            oil_flexible: self.oil_flexible,
            oil_user_disabled: self.oil_user_disabled,
            oil: self.oil.to_kodo(),
            tires: self.tires.to_kodo(),
            scheduled: self.scheduled.to_kodo(),
        };
        s.sanitize();
        s
    }

    pub fn from_kodo(mut sched: KodoMaintenanceSchedules) -> Self {
        sched.sanitize();
        Self {
            oil_flexible: sched.oil_flexible,
            oil_user_disabled: sched.oil_user_disabled,
            oil: PersistedMaintenanceSlot::from_kodo(sched.oil),
            tires: PersistedMaintenanceSlot::from_kodo(sched.tires),
            scheduled: PersistedMaintenanceSlot::from_kodo(sched.scheduled),
        }
    }

    pub fn sanitize(&mut self) {
        *self = Self::from_kodo(self.to_kodo());
    }
}

pub(super) fn sanitize_recent_drives(raw: &[PersistedRecentDrive]) -> Vec<PersistedRecentDrive> {
    let valid: Vec<PersistedRecentDrive> = raw
        .iter()
        .filter(|d| {
            d.l_per_100km.is_finite()
                && (0.5..=60.0).contains(&d.l_per_100km)
                && d.dist_km.is_finite()
                && d.dist_km >= 1.0
                && d.dist_km <= 50_000.0
        })
        .cloned()
        .collect();
    if valid.len() > MAX_RECENT_DRIVES {
        valid[valid.len() - MAX_RECENT_DRIVES..].to_vec()
    } else {
        valid
    }
}

fn default_true() -> bool {
    true
}

fn default_legacy_schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GuestSettings {
    #[serde(default = "default_legacy_schema")]
    pub schema: u32,
    pub day_brightness_pct: u8,
    pub night_brightness_pct: u8,
    pub night_trim_step: i8,
    pub night_mode: String,
    pub screen_off_timeout_secs: u16,
    pub wake_for_nav: bool,
    #[serde(default = "default_true")]
    pub audio_breath: bool,
    pub time_format_24h: bool,
    pub timezone: String,
    pub commander_home: String,
    pub favorites_mode: String,
    pub map_north_up: bool,
    pub nav_gain_db: f32,
    pub fm_presets: Vec<FmPreset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached_paired_devices: Vec<CachedPairedDevice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_drives: Vec<PersistedRecentDrive>,
    #[serde(default)]
    pub maintenance_schedules: PersistedMaintenanceSchedules,
}

impl Default for GuestSettings {
    fn default() -> Self {
        Self {
            schema: CURRENT_SETTINGS_SCHEMA,
            day_brightness_pct: 70,
            night_brightness_pct: 35,
            night_trim_step: 0,
            night_mode: "auto".into(),
            screen_off_timeout_secs: 0,
            wake_for_nav: true,
            audio_breath: true,
            time_format_24h: false,
            timezone: DEFAULT_TIMEZONE.into(),
            commander_home: "stock".into(),
            favorites_mode: "toggle_carplay".into(),
            map_north_up: false,
            nav_gain_db: 0.0,
            fm_presets: Vec::new(),
            cached_paired_devices: Vec::new(),
            recent_drives: Vec::new(),
            maintenance_schedules: PersistedMaintenanceSchedules::default(),
        }
    }
}

impl GuestSettings {
    pub fn sanitize(&mut self) {
        if self.schema < CURRENT_SETTINGS_SCHEMA {
            // Schema v1 -> v2 opt-in Maintenance migration: legacy releases defaulted Oil and
            // Tires ON and silently auto-seeded baselines on boot. Reset all legacy slots to
            // disabled with cleared baselines so upgrading existing vehicles never pushes
            // unconfigured 0x0145/0x0131 cluster writes until the driver explicitly opts in.
            self.maintenance_schedules = PersistedMaintenanceSchedules::default();
        }
        self.schema = CURRENT_SETTINGS_SCHEMA;
        self.day_brightness_pct = self.day_brightness_pct.clamp(5, 100);
        self.night_brightness_pct = self.night_brightness_pct.clamp(1, 100);
        self.night_trim_step = self.night_trim_step.clamp(-5, 5);
        if !matches!(self.night_mode.as_str(), "auto" | "day" | "night") {
            self.night_mode = "auto".into();
        }
        if !matches!(self.screen_off_timeout_secs, 0 | 15 | 30 | 60 | 120) {
            self.screen_off_timeout_secs = 0;
        }
        if self.timezone.trim().is_empty() || self.timezone.len() > 64 {
            self.timezone = DEFAULT_TIMEZONE.into();
        }
        self.nav_gain_db = self.nav_gain_db.clamp(-24.0, 12.0);
        self.fm_presets.retain(|p| {
            usize::from(p.slot) < MAX_RADIO_PRESETS && (87_700..=107_900).contains(&p.freq_khz)
        });
        self.fm_presets.truncate(MAX_RADIO_PRESETS);
        self.cached_paired_devices = sanitize_cached_paired_devices(&self.cached_paired_devices);
        self.recent_drives = sanitize_recent_drives(&self.recent_drives);
        self.maintenance_schedules.sanitize();
    }

    pub fn night_mode_policy(&self) -> NightModePolicy {
        match self.night_mode.as_str() {
            "day" => NightModePolicy::Day,
            "night" => NightModePolicy::Night,
            _ => NightModePolicy::Auto,
        }
    }

    pub fn night_override(&self) -> NightModeOverride {
        match self.night_mode.as_str() {
            "day" => NightModeOverride::ForceDay,
            "night" => NightModeOverride::ForceNight,
            _ => NightModeOverride::AutoCarSync,
        }
    }

    /// Kodo `DisplayIllumination` cycle index: `0 = Auto`, `1 = Night`, `2 = Day`.
    pub fn illumination_cycle_idx(&self) -> usize {
        match self.night_mode.as_str() {
            "night" => 1,
            "day" => 2,
            _ => 0,
        }
    }

    /// Kodo `DisplayAutoScreenOff` cycle index (`0=Off, 1=15s, 2=30s, 3=60s, 4=120s`).
    pub fn screen_off_cycle_idx(&self) -> usize {
        match self.screen_off_timeout_secs {
            15 => 1,
            30 => 2,
            60 => 3,
            120 => 4,
            _ => 0,
        }
    }

    pub const fn screen_off_secs_from_cycle(idx: usize) -> u16 {
        match idx {
            1 => 15,
            2 => 30,
            3 => 60,
            4 => 120,
            _ => 0,
        }
    }

    pub fn set_night_override(&mut self, ov: NightModeOverride) {
        self.night_mode = match ov {
            NightModeOverride::AutoCarSync => "auto",
            NightModeOverride::ForceDay => "day",
            NightModeOverride::ForceNight => "night",
        }
        .into();
    }

    pub fn set_commander_mapping(&mut self, home: CommanderHomeMapping, fav: FavoritesMapping) {
        self.commander_home = match home {
            CommanderHomeMapping::StockMazda => "stock",
            CommanderHomeMapping::ShortExitsToGreenlight => "short",
        }
        .into();
        self.favorites_mode = match fav {
            FavoritesMapping::NativeFavorites => "native",
            FavoritesMapping::ToggleCarPlayGreenlight => "toggle_carplay",
        }
        .into();
    }

    pub fn commander_mappings(&self) -> (CommanderHomeMapping, FavoritesMapping) {
        let home = if self.commander_home == "short" {
            CommanderHomeMapping::ShortExitsToGreenlight
        } else {
            CommanderHomeMapping::StockMazda
        };
        let fav = if self.favorites_mode == "native" || self.commander_home == "short" {
            FavoritesMapping::NativeFavorites
        } else {
            FavoritesMapping::ToggleCarPlayGreenlight
        };
        (home, fav)
    }

    /// Kodo `CarPlayCommanderHome` cycle index (`0="Stock + Fav", 1="Stock Mazda", 2="Short Home"`).
    pub fn commander_home_cycle_idx(&self) -> usize {
        match self.commander_mappings() {
            (CommanderHomeMapping::ShortExitsToGreenlight, _) => 2,
            (CommanderHomeMapping::StockMazda, FavoritesMapping::NativeFavorites) => 1,
            (CommanderHomeMapping::StockMazda, FavoritesMapping::ToggleCarPlayGreenlight) => 0,
        }
    }

    pub const fn commander_home_from_cycle(idx: usize) -> (CommanderHomeMapping, FavoritesMapping) {
        match idx {
            1 => (
                CommanderHomeMapping::StockMazda,
                FavoritesMapping::NativeFavorites,
            ),
            2 => (
                CommanderHomeMapping::ShortExitsToGreenlight,
                FavoritesMapping::NativeFavorites,
            ),
            _ => (
                CommanderHomeMapping::StockMazda,
                FavoritesMapping::ToggleCarPlayGreenlight,
            ),
        }
    }

    pub fn save_fm_preset(&mut self, slot: u8, freq_khz: u32, label: Option<String>) -> bool {
        if usize::from(slot) >= MAX_RADIO_PRESETS || !(87_700..=107_900).contains(&freq_khz) {
            return false;
        }
        let clean_label = label
            .unwrap_or_else(|| format!("{:.1} FM", freq_khz as f64 / 1000.0))
            .chars()
            .take(24)
            .collect();
        if let Some(existing) = self.fm_presets.iter_mut().find(|p| p.slot == slot) {
            existing.freq_khz = freq_khz;
            existing.label = clean_label;
        } else {
            self.fm_presets.push(FmPreset {
                slot,
                freq_khz,
                label: clean_label,
            });
            self.fm_presets.sort_by_key(|p| p.slot);
        }
        true
    }

    pub fn remove_fm_preset(&mut self, slot: u8) -> bool {
        let before = self.fm_presets.len();
        self.fm_presets.retain(|p| p.slot != slot);
        self.fm_presets.len() != before
    }
}
