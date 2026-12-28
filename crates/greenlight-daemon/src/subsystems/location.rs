// SPDX-License-Identifier: GPL-3.0-or-later
//! Layer-2 hardware GNSS -> CarPlay `SendLocation` NMEA bridge and native offline Maps feed.

use greenlight_carplay::{
    BenchLocationFeed, ContinuityCommand, GnssFix, GnssFixQuality as CarPlayGnssFixQuality,
    NmeaSentenceMask, encode_gpgga, encode_gphdt, encode_gprmc, encode_gpvtg, encode_nmea_bundle,
    verify_nmea_sentence,
};
use mzd_protocol::{GnssFixObservation, GnssFixQuality as MzdGnssFixQuality};
use std::time::{SystemTime, UNIX_EPOCH};

/// Window (`ms`) after receiving a valid Layer-1 hardware GNSS fix during which opt-in
/// `BenchLocationFeed` stays suppressed so real vehicle GNSS always takes precedence.
pub const REAL_GNSS_BENCH_SUPPRESS_MS: u64 = 10_000;

/// Native offline Maps action produced by [`LocationFeedController::on_gnss_fix`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GnssMapsAction {
    Fix {
        lat_deg: f64,
        lon_deg: f64,
        heading_deg: f32,
        speed_mps: f32,
        horizontal_accuracy_m: f32,
        timestamp_ms: u64,
    },
    Lost,
    None,
}

/// Convert a validated Layer-1 [`GnssFixObservation`] (`EvtGnssFix` `0x0017`) into a
/// `greenlight_carplay::GnssFix` for CarPlay iAP2 `LocationInformation`.
///
/// Fails closed (`None`) whenever `obs.fix_quality == Invalid` or coordinates are missing /
/// out of WGS84 bounds (`[-90..=90]`, `[-180..=180]`), preventing indoor antenna-open invalid
/// epochs from ever reaching `cprxd` or iOS `locationd`.
pub fn gnss_obs_to_carplay_fix(obs: &GnssFixObservation, fallback_utc_ms: u64) -> Option<GnssFix> {
    if !obs.has_valid_fix() {
        return None;
    }
    let lat_e7 = obs.lat_e7?;
    let lon_e7 = obs.lon_e7?;
    if !(-900_000_000..=900_000_000).contains(&lat_e7)
        || !(-1_800_000_000..=1_800_000_000).contains(&lon_e7)
    {
        return None;
    }
    let fix_quality = match obs.fix_quality {
        MzdGnssFixQuality::Invalid => return None,
        MzdGnssFixQuality::Gps => CarPlayGnssFixQuality::GpsFix,
        MzdGnssFixQuality::Dgps => CarPlayGnssFixQuality::DgpsFix,
        MzdGnssFixQuality::DeadReckoning => CarPlayGnssFixQuality::DeadReckoning,
    };
    let timestamp_utc_ms = obs
        .utc_ms
        .filter(|&ms| ms >= 0)
        .map_or(fallback_utc_ms, |ms| ms as u64);
    let latitude_deg = f64::from(lat_e7) * 1e-7;
    let longitude_deg = f64::from(lon_e7) * 1e-7;
    let altitude_m = obs.alt_mm.map_or(0.0, |mm| (mm as f32) * 1e-3);
    let geoid_separation_m = obs.geoid_sep_mm.map_or(0.0, |mm| (mm as f32) * 1e-3);
    let speed_kph = obs.speed_cm_s.map_or(0.0, |cm_s| (cm_s as f32) * 0.036);
    let heading_deg = obs
        .heading_mdeg
        .map_or(0.0, |mdeg| ((mdeg as f32) * 1e-3).rem_euclid(360.0));
    let hdop = obs.hdop_e2.map_or(1.0, |h| (h as f32) * 0.01);

    let fix = GnssFix {
        timestamp_utc_ms,
        latitude_deg,
        longitude_deg,
        altitude_m,
        geoid_separation_m,
        speed_kph,
        heading_deg,
        satellites: obs.satellites.min(99),
        hdop,
        fix_quality,
    };
    fix.has_valid_finite_position().then_some(fix)
}

/// Build the canonical `\r\n`-terminated NMEA-0183 sentence bundle for `cprxd`'s
/// `ContinuityCommand::SendLocation` matching iOS's active [`NmeaSentenceMask`].
///
/// Prefers Layer-1's checksum-verified `$GP*`/`$GN*` raw sentences (`$xxGGA`, `$xxRMC` already
/// 1024-week rollover-normalized by `mzdd`, `$xxVTG`, `$xxHDT`) and cleanly synthesizes any
/// requested-but-absent sentence (e.g. `$GPHDT` when Mazda's ST Teseo II omits HDT yet provides
/// valid `heading_mdeg`, or minimal synthetic fixes without NMEA TLVs). Never fabricates a
/// 1970 `$GPRMC` when `obs.utc_ms` is absent or a fake `0.0°` `$GPHDT` when heading is absent.
pub fn build_carplay_nmea_sentences(
    obs: &GnssFixObservation,
    fix: &GnssFix,
    mask: NmeaSentenceMask,
) -> Vec<String> {
    let mut raw_gga: Option<String> = None;
    let mut raw_rmc: Option<String> = None;
    let mut raw_vtg: Option<String> = None;
    let mut raw_hdt: Option<String> = None;

    for sentence in &obs.nmea_sentences {
        let trimmed = sentence.trim_end_matches(['\r', '\n']);
        if !verify_nmea_sentence(trimmed) {
            continue;
        }
        let Some(rest) = trimmed.strip_prefix('$') else {
            continue;
        };
        let Some((tag, _)) = rest.split_once(',') else {
            continue;
        };
        if tag.len() != 5 {
            continue;
        }
        // Only accept GPS (`GP`) and combined GNSS (`GN`) talkers matching `cprxd`'s allowlist.
        if !matches!(&tag[0..2], "GP" | "GN") {
            continue;
        }
        let body = rest.split_once('*').map_or(rest, |(b, _)| b);
        let canonical = format!("{trimmed}\r\n");
        match &tag[2..5] {
            "GGA" => {
                // Never forward a quality-0 GGA sentence to iOS `locationd`.
                if body
                    .split(',')
                    .nth(6)
                    .is_some_and(|q| !q.is_empty() && q != "0")
                {
                    raw_gga = Some(canonical);
                }
            }
            "RMC" => {
                // Never forward a Void (`V`) RMC sentence to iOS `locationd`.
                if body.split(',').nth(2) == Some("A") {
                    raw_rmc = Some(canonical);
                }
            }
            "VTG" => raw_vtg = Some(canonical),
            "HDT" => raw_hdt = Some(canonical),
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(4);
    if mask.gpgga {
        out.push(raw_gga.unwrap_or_else(|| encode_gpgga(fix)));
    }
    if mask.gprmc {
        if let Some(rmc) = raw_rmc {
            out.push(rmc);
        } else if obs.utc_ms.is_some() {
            out.push(encode_gprmc(fix));
        }
    }
    if mask.gpvtg {
        out.push(raw_vtg.unwrap_or_else(|| encode_gpvtg(fix)));
    }
    if mask.gphdt {
        if let Some(hdt) = raw_hdt {
            out.push(hdt);
        } else if obs.heading_mdeg.is_some() {
            out.push(encode_gphdt(fix));
        }
    }
    out
}

/// Owned Layer-2 GNSS & CarPlay `LocationControl` stream controller.
///
/// Models iOS location streaming as `active_mask: Option<NmeaSentenceMask>` so an inactive
/// stream can never retain a stale NMEA sentence mask.
pub(super) struct LocationFeedController {
    bench_feed: Option<BenchLocationFeed>,
    active_mask: Option<NmeaSentenceMask>,
    gnss_fix_valid: bool,
    last_real_gnss_ms: Option<u64>,
    last_gnss_heading_deg: f32,
}

impl LocationFeedController {
    pub(super) fn new() -> Self {
        let start_utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1_764_966_000_000);
        Self {
            bench_feed: BenchLocationFeed::madison_bench_if_enabled(start_utc_ms),
            active_mask: None,
            gnss_fix_valid: false,
            last_real_gnss_ms: None,
            last_gnss_heading_deg: 0.0,
        }
    }

    pub(super) fn on_location_control(&mut self, active: bool, mask: NmeaSentenceMask) {
        let next = active.then_some(mask);
        if self.active_mask != next {
            self.active_mask = next;
            let eff = next.unwrap_or_else(NmeaSentenceMask::empty);
            gl_log!(
                "CARPLAY_LOCATION_CONTROL: active={active} gpgga={} gprmc={} gpvtg={} gphdt={}",
                eff.gpgga,
                eff.gprmc,
                eff.gpvtg,
                eff.gphdt
            );
        }
    }

    pub(super) fn clear_streaming(&mut self) {
        self.active_mask = None;
    }

    pub(super) fn on_gnss_fix(
        &mut self,
        obs: &GnssFixObservation,
        now_ms: u64,
    ) -> (GnssMapsAction, Option<ContinuityCommand>) {
        let fallback_utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let Some(fix) = gnss_obs_to_carplay_fix(obs, fallback_utc_ms) else {
            if self.gnss_fix_valid {
                self.gnss_fix_valid = false;
                gl_log!("GNSS_FIX_STATE: locked=false");
                return (GnssMapsAction::Lost, None);
            }
            return (GnssMapsAction::None, None);
        };

        if !self.gnss_fix_valid {
            self.gnss_fix_valid = true;
            gl_log!(
                "GNSS_FIX_STATE: locked=true quality={:?} sats={} nmea={}",
                obs.fix_quality,
                obs.satellites,
                obs.nmea_sentences.len()
            );
        }
        self.last_real_gnss_ms = Some(now_ms);
        if let Some(mdeg) = obs.heading_mdeg {
            self.last_gnss_heading_deg = ((mdeg as f32) * 1e-3).rem_euclid(360.0);
        }

        let cont_cmd = self.active_mask.and_then(|mask| {
            let nmea_sentences = build_carplay_nmea_sentences(obs, &fix, mask);
            (!nmea_sentences.is_empty()).then_some(ContinuityCommand::SendLocation {
                fix,
                nmea_sentences,
            })
        });

        let speed_mps = obs
            .speed_cm_s
            .map_or(0.0, |cm_s| ((cm_s as f32) * 0.01).clamp(0.0, 120.0));
        let horizontal_accuracy_m = obs
            .hdop_e2
            .map_or(10.0, |h| ((h as f32) * 0.01 * 5.0).clamp(1.0, 200.0));
        let action = GnssMapsAction::Fix {
            lat_deg: fix.latitude_deg,
            lon_deg: fix.longitude_deg,
            heading_deg: self.last_gnss_heading_deg,
            speed_mps,
            horizontal_accuracy_m,
            timestamp_ms: obs.observed_mono_ms.max(now_ms),
        };
        (action, cont_cmd)
    }

    pub(super) fn tick_bench_feed(&mut self, now_ms: u64) -> Option<ContinuityCommand> {
        let mask = self.active_mask?;
        let real_gnss_active = self
            .last_real_gnss_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < REAL_GNSS_BENCH_SUPPRESS_MS);
        if real_gnss_active {
            return None;
        }
        let fix = self.bench_feed.as_mut()?.tick(now_ms)?;
        let nmea_sentences = encode_nmea_bundle(&fix, mask);
        Some(ContinuityCommand::SendLocation {
            fix,
            nmea_sentences,
        })
    }

    #[cfg(test)]
    pub(super) const fn is_streaming(&self) -> bool {
        self.active_mask.is_some()
    }

    #[cfg(test)]
    pub(super) fn active_mask(&self) -> NmeaSentenceMask {
        self.active_mask.unwrap_or_else(NmeaSentenceMask::empty)
    }
}
