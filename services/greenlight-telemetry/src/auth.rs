// SPDX-License-Identifier: GPL-3.0-or-later
//! Constant-time Bearer token authentication and bounded-memory LRU rate limiting.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Hard cap on tracked keys per rate-limit map so IP/device floods cannot OOM a 128 MiB container.
pub const MAX_TRACKED_KEYS: usize = 4_096;
/// Max authentication failures per IP within 1 hour before returning 429.
pub const MAX_AUTH_FAILURES_PER_HOUR: u32 = 30;
/// Max invalid upload attempts (bad magic/corrupt gzip) per IP within 1 hour before returning 429.
pub const MAX_BAD_UPLOADS_PER_HOUR: u32 = 60;

const HOUR: Duration = Duration::from_secs(3_600);
const DAY: Duration = Duration::from_secs(86_400);

/// Constant-time `Authorization: Bearer <token>` comparison via SHA-256 digest equality
/// (eliminates both byte-timing and length-timing side channels).
pub fn verify_bearer_token(headers: &HeaderMap, expected: &str) -> bool {
    let Some(raw) = headers.get(axum::http::header::AUTHORIZATION) else {
        return false;
    };
    let Ok(val) = raw.to_str() else {
        return false;
    };
    let Some(presented) = val.strip_prefix("Bearer ") else {
        return false;
    };
    if presented.is_empty() {
        return false;
    }
    let exp_hash = Sha256::digest(expected.as_bytes());
    let got_hash = Sha256::digest(presented.as_bytes());
    bool::from(exp_hash.as_slice().ct_eq(got_hash.as_slice()))
}

/// True when `peer_ip` is a trusted local reverse proxy (loopback, RFC 1918 private,
/// link-local, or IPv6 ULA/loopback, including IPv4-mapped IPv6 addresses).
pub fn is_trusted_proxy(peer_ip: IpAddr) -> bool {
    match peer_ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.is_loopback() || v4.is_private() || v4.is_link_local()
            } else {
                v6.is_loopback()
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                    || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        }
    }
}

/// Extract client IP from `X-Real-IP` strictly when `peer_ip` is a trusted proxy and exactly
/// one valid `X-Real-IP` header is present; fails closed to `peer_ip` on untrusted peers,
/// duplicate headers, or malformed values.
pub fn extract_client_ip(headers: &HeaderMap, peer_ip: IpAddr) -> IpAddr {
    if !is_trusted_proxy(peer_ip) {
        return peer_ip;
    }
    let mut vals = headers.get_all("x-real-ip").iter();
    let Some(first) = vals.next() else {
        return peer_ip;
    };
    if vals.next().is_some() {
        return peer_ip;
    }
    first
        .to_str()
        .ok()
        .and_then(|s| s.trim().parse::<IpAddr>().ok())
        .unwrap_or(peer_ip)
}

/// Normalize a client IP into its rate-limit bucket key:
/// - IPv4 and IPv4-mapped IPv6 (`::ffff:a.b.c.d`) map to the canonical IPv4 address.
/// - Native IPv6 addresses map to their `/64` prefix (zeroing the lower 64 interface-ID bits)
///   so rotating SLAAC/privacy addresses within one `/64` share a single rate-limit bucket.
pub fn rate_limit_ip_key(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.to_string()
            } else {
                let segs = v6.segments();
                let prefix = Ipv6Addr::new(segs[0], segs[1], segs[2], segs[3], 0, 0, 0, 0);
                format!("{prefix}/64")
            }
        }
    }
}

struct WindowEntry {
    last_seen: Instant,
    stamps: VecDeque<Instant>,
}

struct BoundedWindowMap {
    entries: HashMap<String, WindowEntry>,
    max_keys: usize,
}

impl BoundedWindowMap {
    fn new(max_keys: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_keys,
        }
    }

    fn prune_entry(entry: &mut WindowEntry, now: Instant, max_age: Duration) {
        while let Some(&front) = entry.stamps.front() {
            if now.saturating_duration_since(front) >= max_age {
                entry.stamps.pop_front();
            } else {
                break;
            }
        }
    }

    fn counts(&mut self, key: &str, now: Instant, max_age: Duration) -> (u32, u32) {
        let Some(entry) = self.entries.get_mut(key) else {
            return (0, 0);
        };
        Self::prune_entry(entry, now, max_age);
        entry.last_seen = now;
        let day_count = entry.stamps.len() as u32;
        let hour_count = entry
            .stamps
            .iter()
            .rev()
            .take_while(|&&ts| now.saturating_duration_since(ts) < HOUR)
            .count() as u32;
        (hour_count, day_count)
    }

    fn record(&mut self, key: &str, now: Instant, max_age: Duration, cap_stamps: usize) {
        if !self.entries.contains_key(key) && self.entries.len() >= self.max_keys {
            self.evict_lru();
        }
        let entry = self
            .entries
            .entry(key.to_string())
            .or_insert_with(|| WindowEntry {
                last_seen: now,
                stamps: VecDeque::new(),
            });
        Self::prune_entry(entry, now, max_age);
        entry.last_seen = now;
        if entry.stamps.len() >= cap_stamps {
            entry.stamps.pop_front();
        }
        entry.stamps.push_back(now);
    }

    fn evict_lru(&mut self) {
        if let Some(oldest_key) = self
            .entries
            .iter()
            .min_by_key(|(_, e)| e.last_seen)
            .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest_key);
        }
    }
}

struct RateLimiterInner {
    upload_by_ip: BoundedWindowMap,
    upload_by_device: BoundedWindowMap,
    auth_fail_by_ip: BoundedWindowMap,
    bad_upload_by_ip: BoundedWindowMap,
}

/// Thread-safe, bounded-memory sliding-window rate limiter for uploads and auth failures.
pub struct RateLimiter {
    per_hour: u32,
    per_day: u32,
    inner: Mutex<RateLimiterInner>,
}

impl RateLimiter {
    pub fn new(per_hour: u32, per_day: u32) -> Self {
        Self {
            per_hour,
            per_day,
            inner: Mutex::new(RateLimiterInner {
                upload_by_ip: BoundedWindowMap::new(MAX_TRACKED_KEYS),
                upload_by_device: BoundedWindowMap::new(MAX_TRACKED_KEYS),
                auth_fail_by_ip: BoundedWindowMap::new(MAX_TRACKED_KEYS),
                bad_upload_by_ip: BoundedWindowMap::new(MAX_TRACKED_KEYS),
            }),
        }
    }

    /// Check whether `ip` or `device_id` has exhausted upload or abuse quotas.
    pub fn is_upload_limited(&self, ip: IpAddr, device_id: &str) -> bool {
        let now = Instant::now();
        let ip_key = rate_limit_ip_key(ip);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (bad_h, _) = guard.bad_upload_by_ip.counts(&ip_key, now, HOUR);
        if bad_h >= MAX_BAD_UPLOADS_PER_HOUR {
            return true;
        }
        let (ip_h, ip_d) = guard.upload_by_ip.counts(&ip_key, now, DAY);
        if ip_h >= self.per_hour || ip_d >= self.per_day {
            return true;
        }
        let (dev_h, dev_d) = guard.upload_by_device.counts(device_id, now, DAY);
        dev_h >= self.per_hour || dev_d >= self.per_day
    }

    /// Atomically check upload quota and record a consumed upload slot; returns `false` if limited.
    pub fn check_and_record_upload(&self, ip: IpAddr, device_id: &str) -> bool {
        let now = Instant::now();
        let ip_key = rate_limit_ip_key(ip);
        let cap = (self.per_day.max(self.per_hour) as usize).saturating_add(4);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (bad_h, _) = guard.bad_upload_by_ip.counts(&ip_key, now, HOUR);
        if bad_h >= MAX_BAD_UPLOADS_PER_HOUR {
            return false;
        }
        let (ip_h, ip_d) = guard.upload_by_ip.counts(&ip_key, now, DAY);
        if ip_h >= self.per_hour || ip_d >= self.per_day {
            return false;
        }
        let (dev_h, dev_d) = guard.upload_by_device.counts(device_id, now, DAY);
        if dev_h >= self.per_hour || dev_d >= self.per_day {
            return false;
        }
        guard.upload_by_ip.record(&ip_key, now, DAY, cap);
        guard.upload_by_device.record(device_id, now, DAY, cap);
        true
    }

    /// Record a rejected/malformed upload payload from `ip` to throttle bad-payload floods.
    pub fn record_bad_upload(&self, ip: IpAddr) {
        let now = Instant::now();
        let ip_key = rate_limit_ip_key(ip);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .bad_upload_by_ip
            .record(&ip_key, now, HOUR, (MAX_BAD_UPLOADS_PER_HOUR as usize) + 2);
    }

    /// True if `ip` has exceeded the auth-failure throttle window.
    pub fn is_auth_limited(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let ip_key = rate_limit_ip_key(ip);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (fails, _) = guard.auth_fail_by_ip.counts(&ip_key, now, HOUR);
        fails >= MAX_AUTH_FAILURES_PER_HOUR
    }

    /// Record an authentication failure for `ip`.
    pub fn record_auth_failure(&self, ip: IpAddr) {
        let now = Instant::now();
        let ip_key = rate_limit_ip_key(ip);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.auth_fail_by_ip.record(
            &ip_key,
            now,
            HOUR,
            (MAX_AUTH_FAILURES_PER_HOUR as usize) + 2,
        );
    }
}
