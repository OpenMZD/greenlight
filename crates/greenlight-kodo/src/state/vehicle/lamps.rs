//! Hardware-verified live exterior lamp target derivation (`0x0101` + `10 Hz` `0x0116` / `0x0120`).
//!
//! Explicitly excludes turn-signal and hazard bits (`turn_hazard_mask`) because Gen-1 VIP `0x0101`
//! turn bits refresh at `~1.02 s` and cannot stay phase-locked with the physical `~750 ms` flasher
//! relay.

use mzd_protocol::{
    BODY_VALID_LIGHTS_WIPERS, EXT_LAMP_FRONT_FOG, EXT_LAMP_HIGH_BEAM, EXT_LAMP_PARK,
};

use super::KodoVehicleTelemetry;

/// Hydraulic brake line pressure threshold (`100 kPa` ~ `1.0 bar`) from `10 Hz` `0x0116`
/// (`EvtVehicleDynamics`). Resting baseline at raw `152` is `-19 kPa` (`32.768 kPa/LSB`), so
/// `<= 79 kPa` (3 LSB sensor jitter) stays cleanly idle while any light pedal press (`>= 100 kPa`)
/// triggers brake lamps and CHMSL crisply.
pub const BRAKE_PRESSURE_ACTIVE_KPA: i16 = 100;

/// Normalized exterior lamp brightness targets derived strictly from hardware-verified signals.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExteriorLampTargets {
    /// `0.0` = off, `1.0` = low beam active, `1.55` = high beam active (`EXT_LAMP_HIGH_BEAM`).
    pub headlight: f32,
    /// `0.0` = off, `1.0` = front fog lamps active (`EXT_LAMP_FRONT_FOG`).
    pub fog: f32,
    /// `0.0` = off, `1.0` = parking / tail lamps active (`EXT_LAMP_PARK` or headlights on).
    pub taillight: f32,
    /// `0.0` = off, `1.0` = brake lamps & CHMSL active (`0x0116` pressure or `EXT_LAMP_STOP` fallback).
    pub brake: f32,
}

impl KodoVehicleTelemetry {
    /// Normalized exterior headlight target (`0.0` off, `1.0` low beam, `1.55` high beam) from
    /// `0x0101` (`EvtBodyLightingWipers`), failing closed when `BODY_VALID_LIGHTS_WIPERS` is absent.
    #[inline]
    pub const fn headlight_target(&self) -> f32 {
        if (self.body_lighting.valid_mask & BODY_VALID_LIGHTS_WIPERS) == 0 {
            return 0.0;
        }
        if (self.body_lighting.exterior_lamp_mask & EXT_LAMP_HIGH_BEAM) != 0 {
            return 1.55;
        }
        let mode_active =
            self.body_lighting.headlight_mode != 0 && self.body_lighting.headlight_mode != 0xFF;
        let rls_active = self.body_lighting.rls_headlight_req != 0
            && self.body_lighting.rls_headlight_req != 0xFF;
        if mode_active || rls_active { 1.0 } else { 0.0 }
    }

    /// Normalized front fog lamp target (`0.0` / `1.0`) from `0x0101` (`EXT_LAMP_FRONT_FOG`).
    #[inline]
    pub const fn fog_target(&self) -> f32 {
        if (self.body_lighting.valid_mask & BODY_VALID_LIGHTS_WIPERS) != 0
            && (self.body_lighting.exterior_lamp_mask & EXT_LAMP_FRONT_FOG) != 0
        {
            1.0
        } else {
            0.0
        }
    }

    /// Normalized taillight / parking lamp target (`0.0` / `1.0`) from `0x0101` (`EXT_LAMP_PARK`
    /// or active headlights).
    #[inline]
    pub const fn taillight_target(&self) -> f32 {
        let park_on = (self.body_lighting.valid_mask & BODY_VALID_LIGHTS_WIPERS) != 0
            && (self.body_lighting.exterior_lamp_mask & EXT_LAMP_PARK) != 0;
        if park_on || self.headlight_target() > 0.0 {
            1.0
        } else {
            0.0
        }
    }

    /// Normalized brake lamp / CHMSL target (`0.0` / `1.0`).
    ///
    /// Uses `10 Hz` `0x0116` (`EvtVehicleDynamics`) calibrated hydraulic brake pressure when
    /// `DYNAMICS_VALID_BRAKE_PRESSURE` is present, falling back to `0x0120` `EXT_LAMP_STOP`
    /// (`BodyLightingWipersEvent::is_brake_lamp_on`) when `0x0116` brake pressure is absent.
    #[inline]
    pub const fn brake_target(&self) -> f32 {
        if let Some(kpa) = self.dynamics.brake_pressure_kpa() {
            if kpa >= BRAKE_PRESSURE_ACTIVE_KPA {
                1.0
            } else {
                0.0
            }
        } else if self.body_lighting.is_brake_lamp_on() {
            1.0
        } else {
            0.0
        }
    }

    /// Complete normalized exterior lamp targets (strictly excluding turn signals / hazards).
    #[inline]
    pub const fn exterior_lamp_targets(&self) -> ExteriorLampTargets {
        ExteriorLampTargets {
            headlight: self.headlight_target(),
            fog: self.fog_target(),
            taillight: self.taillight_target(),
            brake: self.brake_target(),
        }
    }
}
