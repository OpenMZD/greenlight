//! Zero-allocation 15-minute Economy Skyline ring and Recent Drives history ring.

use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, PowertrainTelemetry};

use super::{RECENT_DRIVES_MAX, SKYLINE_BUCKET_COUNT, US_MPG_L100_FACTOR};

/// One 1-minute bucket inside the Economy 15-Minute Skyline (`v3.0`, zero heap allocations).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SkylineBucket {
    pub valid: bool,
    /// Canonical fuel consumption for this minute in `L/100km`.
    pub l_per_100km: f32,
    /// True when i-ELOOP regenerated meaningful energy during this minute (renders cyan crest jewel).
    pub had_ieloop_harvest: bool,
}

/// Zero-allocation 15-minute live Economy Skyline ring + instant fuel economy & DFCO fuel-cut tracker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EconomySkylineRing {
    pub buckets: [SkylineBucket; SKYLINE_BUCKET_COUNT],
    pub len: usize,
    /// Current minute-in-progress elapsed seconds (`0.0..60.0`).
    pub bucket_elapsed_s: f32,
    pub bucket_dist_km: f32,
    pub bucket_fuel_l: f32,
    pub bucket_regen_wh: f32,
    /// Sliding ~1 s window accumulators for smooth instant fuel economy & DFCO coast detection.
    pub inst_elapsed_s: f32,
    pub inst_dist_km: f32,
    pub inst_fuel_l: f32,
    pub instant_l_per_100km: Option<f32>,
    pub instant_is_dfco: bool,
    pub dfco_hold_s: f32,
    last_odo_pulse: Option<u32>,
    last_fuel_pulse: Option<u32>,
}

impl Default for EconomySkylineRing {
    fn default() -> Self {
        Self {
            buckets: [SkylineBucket::default(); SKYLINE_BUCKET_COUNT],
            len: 0,
            bucket_elapsed_s: 0.0,
            bucket_dist_km: 0.0,
            bucket_fuel_l: 0.0,
            bucket_regen_wh: 0.0,
            inst_elapsed_s: 0.0,
            inst_dist_km: 0.0,
            inst_fuel_l: 0.0,
            instant_l_per_100km: None,
            instant_is_dfco: false,
            dfco_hold_s: 0.0,
            last_odo_pulse: None,
            last_fuel_pulse: None,
        }
    }
}

impl EconomySkylineRing {
    /// Push a completed 1-minute bucket, shifting older samples left when full (zero alloc).
    pub fn push_bucket(&mut self, bucket: SkylineBucket) {
        if self.len < SKYLINE_BUCKET_COUNT {
            self.buckets[self.len] = bucket;
            self.len += 1;
        } else {
            self.buckets.copy_within(1..SKYLINE_BUCKET_COUNT, 0);
            self.buckets[SKYLINE_BUCKET_COUNT - 1] = bucket;
        }
    }

    /// Integrate unwrapped `0x0107` odometer & fuel pulses into the instant and 1-minute buckets.
    pub fn ingest_pulses(&mut self, eco: &EnergyEconomyEvent) {
        if (eco.valid_mask & EEM_VALID_PULSES) == 0 {
            return;
        }
        let d_odo = match self.last_odo_pulse {
            Some(prev) if eco.odo_pulse_total >= prev => eco.odo_pulse_total - prev,
            _ => 0,
        };
        let d_fuel = match self.last_fuel_pulse {
            Some(prev) if eco.fuel_pulse_total >= prev => eco.fuel_pulse_total - prev,
            _ => 0,
        };
        self.last_odo_pulse = Some(eco.odo_pulse_total);
        self.last_fuel_pulse = Some(eco.fuel_pulse_total);

        // Reject single-step glitch spikes (> 50 m or > 0.2 L in one pulse packet).
        if d_odo <= 250 {
            let km = (d_odo as f32) * 0.0002;
            self.bucket_dist_km += km;
            self.inst_dist_km += km;
        }
        if d_fuel <= 1_000 {
            let l = (d_fuel as f32) * 0.0002;
            self.bucket_fuel_l += l;
            self.inst_fuel_l += l;
        }
    }

    /// Advance 1-second instant economy / DFCO coast detection and 60-second skyline bucketing.
    pub fn step(
        &mut self,
        dt: f32,
        speed_kph_x10: u16,
        regen_w: Option<u16>,
        pt: &PowertrainTelemetry,
        eco: &EnergyEconomyEvent,
    ) {
        let dt = dt.clamp(0.0, 0.1);
        if let Some(rw) = regen_w
            && rw > 0
        {
            self.bucket_regen_wh += (f32::from(rw) * dt) / 3600.0;
        }

        // Instantaneous DFCO (deceleration fuel-cut coast) detection:
        // Moving >= 10 km/h with engine spinning (> 500 RPM or unknown) and real `0x0107`
        // zero-fuel-pulse distance (`dist >= 0.002 km` and `fuel <= 0.000_05 L`).
        // NOTE: Do NOT use `0x0149 svd_fuel_rate_raw` — that field is `SvdFuelRate_D_Actl`
        // (fuel saved by i-stop/i-ELOOP in 8 nL/s), NOT fuel injection rate!
        let moving_fast = speed_kph_x10 >= 100 || pt.pcm_speed_kph_x100.is_some_and(|s| s >= 1_000);
        let engine_running = pt.engine_rpm.is_none_or(|r| r >= 500);
        let zero_pedal = pt.accel_pedal_raw == Some(0);

        self.inst_elapsed_s += dt;
        if self.inst_elapsed_s >= 1.0 {
            let dist = self.inst_dist_km;
            let fuel = self.inst_fuel_l;
            if !moving_fast {
                self.instant_is_dfco = false;
                self.dfco_hold_s = 0.0;
                self.instant_l_per_100km = None;
            } else if engine_running && dist >= 0.002 && fuel <= 0.000_05 {
                self.dfco_hold_s = (self.dfco_hold_s + self.inst_elapsed_s).min(10.0);
                self.instant_is_dfco = true;
                self.instant_l_per_100km = Some(0.0);
            } else if dist >= 0.002 && fuel > 0.000_05 {
                let raw_l100 = ((fuel / dist) * 100.0).clamp(0.5, 60.0);
                self.instant_is_dfco = false;
                self.dfco_hold_s = 0.0;
                self.instant_l_per_100km = Some(match self.instant_l_per_100km {
                    Some(prev) if prev > 0.1 => prev * 0.45 + raw_l100 * 0.55,
                    _ => raw_l100,
                });
            }
            self.inst_elapsed_s = 0.0;
            self.inst_dist_km = 0.0;
            self.inst_fuel_l = 0.0;
        } else if moving_fast
            && engine_running
            && zero_pedal
            && self.inst_dist_km >= 0.002
            && self.inst_fuel_l <= 0.000_05
        {
            self.dfco_hold_s = (self.dfco_hold_s + dt).min(10.0);
            if self.dfco_hold_s >= 0.45 {
                self.instant_is_dfco = true;
                self.instant_l_per_100km = Some(0.0);
            }
        } else if !moving_fast || self.inst_fuel_l > 0.000_05 {
            self.dfco_hold_s = 0.0;
            if !moving_fast {
                self.instant_is_dfco = false;
            }
        }

        // Advance 1-minute Skyline bucket whenever vehicle has valid pulse telemetry.
        if (eco.valid_mask & EEM_VALID_PULSES) != 0 {
            self.bucket_elapsed_s += dt;
            if self.bucket_elapsed_s >= 60.0 {
                let bucket = if self.bucket_dist_km >= 0.05 && self.bucket_fuel_l > 0.0005 {
                    SkylineBucket {
                        valid: true,
                        l_per_100km: ((self.bucket_fuel_l / self.bucket_dist_km) * 100.0)
                            .clamp(1.0, 50.0),
                        had_ieloop_harvest: self.bucket_regen_wh >= 0.15,
                    }
                } else if self.bucket_dist_km >= 0.05 && self.bucket_fuel_l <= 0.0005 {
                    // Sustained downhill DFCO coast minute -> clamp to high efficiency floor
                    SkylineBucket {
                        valid: true,
                        l_per_100km: 3.9, // ~60 MPG
                        had_ieloop_harvest: self.bucket_regen_wh >= 0.10,
                    }
                } else {
                    SkylineBucket {
                        valid: false,
                        l_per_100km: 0.0,
                        had_ieloop_harvest: false,
                    }
                };
                if bucket.valid {
                    self.push_bucket(bucket);
                }
                self.bucket_elapsed_s = 0.0;
                self.bucket_dist_km = 0.0;
                self.bucket_fuel_l = 0.0;
                self.bucket_regen_wh = 0.0;
            }
        }
    }

    /// Clear live skyline history (e.g., on confirmed `Reset Average Fuel`).
    pub fn reset(&mut self) {
        let last_odo = self.last_odo_pulse;
        let last_fuel = self.last_fuel_pulse;
        *self = Self::default();
        self.last_odo_pulse = last_odo;
        self.last_fuel_pulse = last_fuel;
    }

    /// Current live in-progress minute reading (if >= 0.03 km driven so far in this minute).
    pub fn live_bucket(&self) -> Option<SkylineBucket> {
        if self.bucket_dist_km >= 0.03 && self.bucket_fuel_l > 0.0003 {
            Some(SkylineBucket {
                valid: true,
                l_per_100km: ((self.bucket_fuel_l / self.bucket_dist_km) * 100.0).clamp(1.0, 50.0),
                had_ieloop_harvest: self.bucket_regen_wh >= 0.15,
            })
        } else {
            None
        }
    }

    /// Seed synthetic buckets cleanly for offline GPU preview captures & unit tests.
    pub fn seed_mpg_samples(&mut self, mpg_values: &[f32], harvest_flags: &[bool]) {
        self.len = 0;
        for (i, &mpg) in mpg_values.iter().take(SKYLINE_BUCKET_COUNT).enumerate() {
            if mpg > 0.5 {
                let harvest = harvest_flags.get(i).copied().unwrap_or(false);
                self.push_bucket(SkylineBucket {
                    valid: true,
                    l_per_100km: US_MPG_L100_FACTOR / mpg,
                    had_ieloop_harvest: harvest,
                });
            }
        }
    }
}

/// One persisted prior-drive economy record inside [`RecentDrivesRing`] (zero heap allocations).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecentDriveEntry {
    /// Canonical drive average fuel consumption in `L/100km`.
    pub l_per_100km: f32,
    /// Completed drive distance in km (`>= 1.0 km` to record).
    pub dist_km: f32,
    /// UTC epoch day (`unix_s / 86400`), or `0` if wall clock was unsynced.
    pub utc_day: u32,
}

/// Zero-allocation ring of up to 6 persisted recent drive averages (`v3.0` Recent Drives pillars).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecentDrivesRing {
    pub entries: [RecentDriveEntry; RECENT_DRIVES_MAX],
    pub len: usize,
}

impl RecentDrivesRing {
    pub fn push(&mut self, entry: RecentDriveEntry) {
        if !entry.l_per_100km.is_finite()
            || entry.l_per_100km <= 0.1
            || !entry.dist_km.is_finite()
            || entry.dist_km < 1.0
        {
            return;
        }
        if self.len < RECENT_DRIVES_MAX {
            self.entries[self.len] = entry;
            self.len += 1;
        } else {
            self.entries.copy_within(1..RECENT_DRIVES_MAX, 0);
            self.entries[RECENT_DRIVES_MAX - 1] = entry;
        }
    }

    pub fn set_from_slice(&mut self, src: &[RecentDriveEntry]) {
        self.len = 0;
        for &e in src.iter().rev().take(RECENT_DRIVES_MAX).rev() {
            self.push(e);
        }
    }

    pub fn as_slice(&self) -> &[RecentDriveEntry] {
        &self.entries[..self.len]
    }
}
