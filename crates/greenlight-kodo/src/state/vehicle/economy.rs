//! Zero-allocation 15-minute Economy Skyline ring, packet-driven instant MPG ring, and Recent Drives.

use mzd_protocol::{EEM_VALID_PULSES, EnergyEconomyEvent, PowertrainTelemetry};

use super::{
    FuelEconomyUnit, INST_PULSE_WINDOW, RECENT_DRIVES_MAX, SKYLINE_BUCKET_COUNT, US_MPG_L100_FACTOR,
};

/// One 1-minute bucket inside the Economy 15-Minute History (`zero heap allocations`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SkylineBucket {
    pub valid: bool,
    /// Canonical fuel consumption for this minute in `L/100km`.
    pub l_per_100km: f32,
    /// True when i-ELOOP regenerated meaningful energy during this minute (renders cyan crest jewel).
    pub had_ieloop_harvest: bool,
}

/// Zero-allocation 15-minute live Economy History ring + packet-driven instant MPG & DFCO tracker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EconomySkylineRing {
    pub buckets: [SkylineBucket; SKYLINE_BUCKET_COUNT],
    pub len: usize,
    /// Current minute-in-progress elapsed seconds (`0.0..60.0`).
    pub bucket_elapsed_s: f32,
    pub bucket_dist_km: f32,
    pub bucket_fuel_l: f32,
    pub bucket_regen_wh: f32,
    /// Packet-driven sliding window of the last `INST_PULSE_WINDOW` (`4`) `0x0107` packets
    /// `(dist_km, fuel_l)` — eliminates beat aliasing against Mazda's `1.089 s` pulse cadence.
    pub inst_packets: [(f32, f32); INST_PULSE_WINDOW],
    pub inst_packets_len: usize,
    /// Consecutive moving `0x0107` packets with zero fuel pulses (for DFCO coast gating).
    pub consec_zero_fuel_moving: u8,
    /// Elapsed wall time since the most recent accepted `0x0107` motion packet (staleness guard).
    pub since_last_pulse_s: f32,
    pub instant_l_per_100km: Option<f32>,
    pub instant_is_dfco: bool,
    pub dfco_hold_s: f32,
    dfco_flush_on_fuel: bool,
    pending_fuel_l: f32,
    inst_dirty: bool,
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
            inst_packets: [(0.0, 0.0); INST_PULSE_WINDOW],
            inst_packets_len: 0,
            consec_zero_fuel_moving: 0,
            since_last_pulse_s: 0.0,
            instant_l_per_100km: None,
            instant_is_dfco: false,
            dfco_hold_s: 0.0,
            dfco_flush_on_fuel: false,
            pending_fuel_l: 0.0,
            inst_dirty: false,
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

    #[inline]
    fn clear_instant_window(&mut self) {
        self.inst_packets = [(0.0, 0.0); INST_PULSE_WINDOW];
        self.inst_packets_len = 0;
        self.consec_zero_fuel_moving = 0;
        self.dfco_flush_on_fuel = false;
        self.pending_fuel_l = 0.0;
        self.inst_dirty = false;
    }

    #[inline]
    fn push_inst_packet(&mut self, dist_km: f32, fuel_l: f32) {
        if self.inst_packets_len < INST_PULSE_WINDOW {
            self.inst_packets[self.inst_packets_len] = (dist_km, fuel_l);
            self.inst_packets_len += 1;
        } else {
            self.inst_packets.copy_within(1..INST_PULSE_WINDOW, 0);
            self.inst_packets[INST_PULSE_WINDOW - 1] = (dist_km, fuel_l);
        }
    }

    /// Integrate unwrapped `0x0107` odometer & fuel pulses into the sliding packet ring and
    /// 1-minute history bucket.
    ///
    /// Ignores non-`0x0107` merged `EnergyEconomyEvent` snapshots (`d_odo == 0 && d_fuel == 0`) so
    /// unrelated `0x0149`/`0x0153` traffic never dilutes the 4-packet sliding window.
    pub fn ingest_pulses(&mut self, eco: &EnergyEconomyEvent) {
        if (eco.valid_mask & EEM_VALID_PULSES) == 0 {
            return;
        }
        let (Some(prev_odo), Some(prev_fuel)) = (self.last_odo_pulse, self.last_fuel_pulse) else {
            self.last_odo_pulse = Some(eco.odo_pulse_total);
            self.last_fuel_pulse = Some(eco.fuel_pulse_total);
            return;
        };
        self.last_odo_pulse = Some(eco.odo_pulse_total);
        self.last_fuel_pulse = Some(eco.fuel_pulse_total);

        if eco.odo_pulse_total < prev_odo || eco.fuel_pulse_total < prev_fuel {
            self.clear_instant_window();
            self.instant_l_per_100km = None;
            self.instant_is_dfco = false;
            self.dfco_hold_s = 0.0;
            return;
        }

        let d_odo = eco.odo_pulse_total - prev_odo;
        let d_fuel = eco.fuel_pulse_total - prev_fuel;
        if d_odo == 0 && d_fuel == 0 {
            return;
        }

        // Reject single-step glitch spikes (> 120 m or > 0.2 L in one pulse packet).
        if d_odo > 600 || d_fuel > 1_000 {
            return;
        }

        let km = (d_odo as f32) * 0.0002;
        let l = (d_fuel as f32) * 0.0002;
        self.bucket_dist_km += km;
        self.bucket_fuel_l += l;

        if d_odo == 0 {
            self.pending_fuel_l += l;
            return;
        }

        let pkt_fuel = l + self.pending_fuel_l;
        self.pending_fuel_l = 0.0;
        if (self.instant_is_dfco || self.dfco_flush_on_fuel) && pkt_fuel > 0.000_05 {
            // Flush zero-fuel coast packets when fuel resumes (even if `step()` already exited
            // DFCO on throttle press or deceleration below 10 km/h) so instant MPG recovers cleanly.
            self.inst_packets_len = 0;
            self.dfco_flush_on_fuel = false;
        }
        self.push_inst_packet(km, pkt_fuel);
        if km >= 0.002 && pkt_fuel <= 0.000_05 {
            self.consec_zero_fuel_moving = self.consec_zero_fuel_moving.saturating_add(1);
        } else {
            self.consec_zero_fuel_moving = 0;
        }
        self.since_last_pulse_s = 0.0;
        self.inst_dirty = true;
    }

    /// Advance packet-driven instant economy, strict DFCO fuel-cut gating, and 60-second bucketing.
    pub fn step(
        &mut self,
        dt: f32,
        speed_kph_x10: u16,
        regen_w: Option<u16>,
        pt: &PowertrainTelemetry,
        eco: &EnergyEconomyEvent,
    ) {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        if let Some(rw) = regen_w
            && rw > 0
        {
            self.bucket_regen_wh += (f32::from(rw) * dt) / 3600.0;
        }

        // Minimum speed floor (`8 km/h` ≈ `5 mph`) displays `---` at idle/crawl.
        let moving_ok = speed_kph_x10 >= 80 || pt.pcm_speed_kph_x100.is_some_and(|s| s >= 800);
        // DFCO fuel-cut coast requires `>= 10 km/h`, engine spinning (`>= 500 RPM` or unknown),
        // and either lifted accelerator pedal (`accel_pedal_raw == Some(0)`) with a verified
        // zero-fuel moving packet OR `>= 2` consecutive zero-fuel moving `0x0107` packets so
        // light-throttle pulse quantization never flashes infinity.
        // NOTE: Do NOT use `0x0149 svd_fuel_rate_raw` — that field is `SvdFuelRate_D_Actl`
        // (fuel saved by i-stop/i-ELOOP in 8 nL/s), NOT fuel injection rate!
        let moving_fast = speed_kph_x10 >= 100 || pt.pcm_speed_kph_x100.is_some_and(|s| s >= 1_000);
        let engine_running = pt.engine_rpm.is_none_or(|r| r >= 500);
        let zero_pedal = pt.accel_pedal_raw == Some(0);

        self.since_last_pulse_s = (self.since_last_pulse_s + dt).min(30.0);

        if !moving_ok || self.since_last_pulse_s > 6.0 {
            self.instant_is_dfco = false;
            self.dfco_hold_s = 0.0;
            self.instant_l_per_100km = None;
            self.clear_instant_window();
        } else {
            let dfco_sustained = self.consec_zero_fuel_moving >= 2;
            let dfco_zero_pedal = zero_pedal && self.consec_zero_fuel_moving >= 1;
            if moving_fast && engine_running && (dfco_sustained || dfco_zero_pedal) {
                self.dfco_hold_s = (self.dfco_hold_s + dt).min(10.0);
                if dfco_sustained || self.dfco_hold_s >= 0.45 {
                    self.instant_is_dfco = true;
                    self.dfco_flush_on_fuel = true;
                    self.instant_l_per_100km = Some(0.0);
                    self.inst_dirty = false;
                }
            } else {
                let was_dfco = self.instant_is_dfco;
                self.dfco_hold_s = 0.0;
                self.instant_is_dfco = false;
                if was_dfco {
                    // Strip trailing zero-fuel coast packets on DFCO exit so immediate throttle
                    // reapplication never spikes MPG over stale coast distance, and clear `0.0`
                    // if no fueled packets remain in the ring.
                    while self.inst_packets_len > 0
                        && self.inst_packets[self.inst_packets_len - 1].1 <= 0.000_05
                    {
                        self.inst_packets_len -= 1;
                    }
                    if self.inst_packets_len == 0 {
                        self.instant_l_per_100km = None;
                    }
                    self.inst_dirty = true;
                }
            }

            if !self.instant_is_dfco
                && self.inst_packets_len > 0
                && (self.inst_dirty || self.instant_l_per_100km.is_none())
            {
                let mut sum_dist = 0.0f32;
                let mut sum_fuel = 0.0f32;
                for &(d, f) in &self.inst_packets[..self.inst_packets_len] {
                    sum_dist += d;
                    sum_fuel += f;
                }
                if sum_dist >= 0.002 && sum_fuel > 0.000_05 {
                    let raw_l100 = ((sum_fuel / sum_dist) * 100.0).clamp(0.5, 60.0);
                    self.instant_l_per_100km = Some(match self.instant_l_per_100km {
                        Some(prev) if prev > 0.1 => prev * 0.35 + raw_l100 * 0.65,
                        _ => raw_l100,
                    });
                } else if self.instant_l_per_100km.is_some_and(|v| v <= 0.05) {
                    self.instant_l_per_100km = None;
                }
                self.inst_dirty = false;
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

    /// Live instantaneous fuel economy formatted in `unit` (capped at `99.9` in MPG/km/L; `None`
    /// during DFCO fuel-cut or `< 8 km/h` idle/crawl).
    #[inline]
    pub fn instant_in_unit(&self, unit: FuelEconomyUnit) -> Option<f32> {
        if self.instant_is_dfco {
            return None;
        }
        self.instant_l_per_100km
            .and_then(|l100| unit.instant_from_l_per_100km(l100))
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

/// Zero-allocation ring of up to 6 persisted recent drive averages (`Recent Drives` pillars).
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
