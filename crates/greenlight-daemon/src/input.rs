// SPDX-License-Identifier: GPL-3.0-or-later
//! Local UDP bench/HIL control socket (`127.0.0.1:49875`).
//!
//! Hardware 100 Hz LVDS touch, Commander/Volume rotary, and 18 Mazda buttons arrive over
//! `/run/mzd/input.sock` (`mzd_adapter.rs`). This module preserves `glctl` / `bench-hil-smoke.py`
//! UDP bench control compatibility with zero Layer-1 hardware access.

use greenlight_carplay::{CommanderHomeMapping, FavoritesMapping, NightModeOverride};
use greenlight_kodo::state::{Screen, SettingCategoryId};
use greenlight_recorder::{FlightEmitter, FlightEvent};
use mzd_protocol::CarKey;
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const GREENLIGHT_CTL_ADDR: &str = "127.0.0.1:49875";
const CTL_AUTO_RELEASE_DELAY: Duration = Duration::from_millis(50);

/// Target Kodo screen or Settings category for local UDP `glctl` bench commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiViewTarget {
    Screen(Screen),
    Settings(SettingCategoryId),
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    Knob(i8),
    Volume(i8),
    Key {
        key: CarKey,
        pressed: bool,
    },
    Touch {
        slot: u8,
        down: bool,
        x: u16,
        y: u16,
    },
    SetView(UiViewTarget),
    SetBrightnessPct(u8),
    SetReverseOverride(bool),
    SetRadioMode(bool),
    SetNightOverride(NightModeOverride),
    SetAutoScreenOffSecs(u16),
    SetWakeForNav(bool),
    SetCommanderMapping {
        home: CommanderHomeMapping,
        favorites: FavoritesMapping,
    },
    SetTimezone(String),
    SaveFmPreset {
        slot: u8,
        freq_khz: u32,
        label: Option<String>,
    },
    RemoveFmPreset {
        slot: u8,
    },
    SetBtPairing(bool),
    ClearPairings,
    MapZoom(f32),
    MapOrientationNorthUp(bool),
    MapRecenter,
    MapGps {
        lat_deg: f64,
        lon_deg: f64,
        heading_deg: f32,
        speed_mps: f32,
    },
    MapGpsClear,
    MapLoadPack(String),
    MapDemo(String),
}

/// Spawn the local UDP control thread (`127.0.0.1:49875`, `glctl` / `bench-hil-smoke.py`).
pub fn spawn_control_udp_thread(ui_events: Arc<Mutex<VecDeque<UiEvent>>>) {
    if let Err(e) = thread::Builder::new()
        .name("gl-udp-ctl".into())
        .spawn(move || {
            let bind_addr = std::env::var("GREENLIGHT_CTL_ADDR")
                .unwrap_or_else(|_| GREENLIGHT_CTL_ADDR.to_string());
            let Ok(sock) = UdpSocket::bind(&bind_addr) else {
                gl_warn!("GREENLIGHT_CTL_UDP_BIND_ERR: {bind_addr}");
                return;
            };
            if let Err(e) = sock.set_read_timeout(Some(Duration::from_millis(20))) {
                gl_warn!("GREENLIGHT_CTL_UDP_TIMEOUT_ERR: {e}");
            }
            let rec = FlightEmitter::new("daemon");
            let mut buf = [0u8; 512];
            let mut pending_releases: Vec<(Instant, CarKey)> = Vec::new();
            gl_log!("GREENLIGHT_CTL_UDP_READY: {bind_addr}");

            loop {
                let now = Instant::now();
                let mut i = 0;
                while i < pending_releases.len() {
                    if now >= pending_releases[i].0 {
                        let (_, key) = pending_releases.swap_remove(i);
                        push_event(
                            &ui_events,
                            UiEvent::Key {
                                key,
                                pressed: false,
                            },
                        );
                    } else {
                        i += 1;
                    }
                }

                match sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        let Ok(text) = std::str::from_utf8(&buf[..n]) else {
                            continue;
                        };
                        for line in text.lines() {
                            let line = line.trim();
                            if line.is_empty() {
                                continue;
                            }
                            parse_udp_line(line, &ui_events, &mut pending_releases, &rec);
                        }
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                        ) => {}
                    Err(_) => thread::sleep(Duration::from_millis(50)),
                }
            }
        })
    {
        gl_warn!("GREENLIGHT_CTL_UDP_THREAD_SPAWN_ERR: {e}");
    }
}

fn push_event(q: &Arc<Mutex<VecDeque<UiEvent>>>, ev: UiEvent) {
    if let Ok(mut guard) = q.lock() {
        if guard.len() >= 128 {
            let _ = guard.pop_front();
        }
        guard.push_back(ev);
    }
}

fn push_auto_release_key(
    q: &Arc<Mutex<VecDeque<UiEvent>>>,
    pending_releases: &mut Vec<(Instant, CarKey)>,
    key: CarKey,
) {
    push_event(q, UiEvent::Key { key, pressed: true });
    pending_releases.push((Instant::now() + CTL_AUTO_RELEASE_DELAY, key));
}

fn parse_udp_line(
    line: &str,
    q: &Arc<Mutex<VecDeque<UiEvent>>>,
    pending_releases: &mut Vec<(Instant, CarKey)>,
    rec: &FlightEmitter,
) {
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.is_empty() {
        return;
    }
    match parts[0] {
        "select" | "push" => push_auto_release_key(q, pending_releases, CarKey::CommanderPush),
        "back" => push_auto_release_key(q, pending_releases, CarKey::Back),
        "mark" => {
            let reason = if parts.len() > 1 {
                parts[1..].join(" ")
            } else {
                "manual".into()
            };
            rec.emit(FlightEvent::Mark {
                reason,
                manual: true,
            });
        }
        _ => {
            let ev = parse_nav_and_input_event(&parts)
                .or_else(|| parse_settings_and_radio_event(&parts))
                .or_else(|| parse_map_event(&parts));
            if let Some(ev) = ev {
                push_event(q, ev);
            }
        }
    }
}

fn parse_nav_and_input_event(parts: &[&str]) -> Option<UiEvent> {
    match parts[0] {
        "home" => Some(UiEvent::SetView(UiViewTarget::Screen(Screen::Home))),
        "view" if parts.len() >= 2 => {
            let view = match parts[1] {
                "carplay" => UiViewTarget::Screen(Screen::CarPlay),
                "camera" | "reverse" => UiViewTarget::Screen(Screen::Reverse),
                "radio" | "fm" | "entertainment" => UiViewTarget::Screen(Screen::Fm),
                "maps" | "nav" | "navigation" => UiViewTarget::Screen(Screen::Maps),
                "settings" => UiViewTarget::Settings(SettingCategoryId::Vehicle),
                "display" => UiViewTarget::Settings(SettingCategoryId::Display),
                "system" => UiViewTarget::Settings(SettingCategoryId::System),
                _ => UiViewTarget::Screen(Screen::Home),
            };
            Some(UiEvent::SetView(view))
        }
        "knob" if parts.len() >= 2 => parts[1].parse::<i8>().ok().map(UiEvent::Knob),
        "vol" | "volume" if parts.len() >= 2 => parts[1].parse::<i8>().ok().map(UiEvent::Volume),
        "touch" if parts.len() >= 4 => {
            let down = parts[1].parse::<u8>().ok()?;
            let x = parts[2].parse::<u16>().ok()?;
            let y = parts[3].parse::<u16>().ok()?;
            Some(UiEvent::Touch {
                slot: 0,
                down: down != 0,
                x: x.min(800),
                y: y.min(480),
            })
        }
        "reverse" if parts.len() >= 2 => Some(UiEvent::SetReverseOverride(matches!(
            parts[1],
            "1" | "on" | "true"
        ))),
        _ => None,
    }
}

fn parse_settings_and_radio_event(parts: &[&str]) -> Option<UiEvent> {
    match parts[0] {
        "brightness" if parts.len() >= 2 => {
            let v = parts[1].parse::<u16>().ok()?;
            // Accept either 0..=100% or legacy 0..=5000 PWM scale seamlessly.
            let pct = if v <= 100 {
                v as u8
            } else {
                ((u32::from(v.min(9800)) * 100) / 5000).min(100) as u8
            };
            Some(UiEvent::SetBrightnessPct(pct))
        }
        "radio" if parts.len() >= 2 => Some(UiEvent::SetRadioMode(matches!(
            parts[1],
            "1" | "on" | "true"
        ))),
        "night" if parts.len() >= 2 => {
            let ov = match parts[1] {
                "on" | "night" | "1" => NightModeOverride::ForceNight,
                "off" | "day" | "0" => NightModeOverride::ForceDay,
                _ => NightModeOverride::AutoCarSync,
            };
            Some(UiEvent::SetNightOverride(ov))
        }
        "screenoff" if parts.len() >= 2 => {
            let secs = match parts[1] {
                "15" => 15,
                "30" => 30,
                "60" => 60,
                "120" => 120,
                _ => 0,
            };
            Some(UiEvent::SetAutoScreenOffSecs(secs))
        }
        "wake-nav" if parts.len() >= 2 => Some(UiEvent::SetWakeForNav(matches!(
            parts[1],
            "1" | "on" | "true"
        ))),
        "home-mode" if parts.len() >= 2 => {
            let (home, favorites) = match parts[1] {
                "short" => (
                    CommanderHomeMapping::ShortExitsToGreenlight,
                    FavoritesMapping::NativeFavorites,
                ),
                // "fav" / "favorites" and any unrecognized mode default to stock Mazda mapping.
                _ => (
                    CommanderHomeMapping::StockMazda,
                    FavoritesMapping::ToggleCarPlayGreenlight,
                ),
            };
            Some(UiEvent::SetCommanderMapping { home, favorites })
        }
        "timezone" if parts.len() >= 2 => Some(UiEvent::SetTimezone(parts[1].to_string())),
        "preset" if parts.len() >= 3 => {
            let slot = parts[1].parse::<u8>().ok()?;
            let freq_khz = parts[2].parse::<u32>().ok()?;
            let label = (parts.len() > 3).then(|| parts[3..].join(" "));
            Some(UiEvent::SaveFmPreset {
                slot,
                freq_khz,
                label,
            })
        }
        "preset-clear" if parts.len() >= 2 => parts[1]
            .parse::<u8>()
            .ok()
            .map(|slot| UiEvent::RemoveFmPreset { slot }),
        "pair" => Some(UiEvent::SetBtPairing(true)),
        "pair-cancel" => Some(UiEvent::SetBtPairing(false)),
        "clear-pairings" => Some(UiEvent::ClearPairings),
        _ => None,
    }
}

fn parse_map_event(parts: &[&str]) -> Option<UiEvent> {
    match parts[0] {
        "map-zoom" if parts.len() >= 2 => parts[1].parse::<f32>().ok().map(UiEvent::MapZoom),
        "map-orient" if parts.len() >= 2 => {
            Some(UiEvent::MapOrientationNorthUp(parts[1] == "north"))
        }
        "map-recenter" => Some(UiEvent::MapRecenter),
        "map-gps" if parts.len() >= 3 => {
            if parts[1] == "clear" {
                Some(UiEvent::MapGpsClear)
            } else {
                let lat_deg = parts[1].parse::<f64>().ok()?;
                let lon_deg = parts[2].parse::<f64>().ok()?;
                let heading_deg = parts.get(3).and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let speed_mps = parts.get(4).and_then(|s| s.parse().ok()).unwrap_or(0.0);
                Some(UiEvent::MapGps {
                    lat_deg,
                    lon_deg,
                    heading_deg,
                    speed_mps,
                })
            }
        }
        "map-pack" if parts.len() >= 2 => Some(UiEvent::MapLoadPack(parts[1..].join(" "))),
        "map-demo" if parts.len() >= 2 => Some(UiEvent::MapDemo(parts[1].to_string())),
        _ => None,
    }
}
