// SPDX-License-Identifier: GPL-3.0-or-later
//! Hardware RTC (`/dev/rtc0`) conversion, system clock sinks, and real-CMU environment gating.

use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Minimum representable Linux `struct rtc_time` UTC timestamp (`1970-01-01T00:00:00Z`,
/// `tm_year == 70`).
pub const RTC_MIN_VALID_UTC_MS: i64 = 0;

/// Maximum representable Linux `struct rtc_time` UTC timestamp (`9999-12-31T23:59:59.999Z`).
pub const RTC_MAX_VALID_UTC_MS: i64 = 253_402_300_799_999;

/// Standard Linux hardware RTC device node (`i.MX6Q` SNVS RTC on Mazda Connect Gen-1 hardware).
pub const RTC0_DEV_PATH: &str = "/dev/rtc0";

/// Linux `_IOW('p', 0x0a, struct rtc_time)` (`0x4024700a` on ARMv7, ARM64, and x86_64 Linux).
#[cfg(target_os = "linux")]
const RTC_SET_TIME: libc::Ioctl = 0x4024_700au32 as libc::Ioctl;

/// C-ABI `struct rtc_time` matching `<linux/rtc.h>` byte-for-byte (`36` bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtcTime {
    pub tm_sec: libc::c_int,
    pub tm_min: libc::c_int,
    pub tm_hour: libc::c_int,
    pub tm_mday: libc::c_int,
    pub tm_mon: libc::c_int,
    pub tm_year: libc::c_int,
    pub tm_wday: libc::c_int,
    pub tm_yday: libc::c_int,
    pub tm_isdst: libc::c_int,
}

const _: () = assert!(std::mem::size_of::<RtcTime>() == 36);

/// Pure-integer Howard Hinnant Gregorian civil date breakdown from days since `1970-01-01`.
fn civil_from_days(days_since_1970: i64) -> (i64, u32, u32) {
    let z = days_since_1970 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

/// Pure-integer Howard Hinnant days since `1970-01-01` for `(year, month, day)`.
pub(super) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m_adj = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Convert Unix epoch milliseconds (`UTC`) to Linux `struct rtc_time` (`tm_year = year - 1900`,
/// `tm_mon = month - 1`, `tm_isdst = 0`).
///
/// Uses floor UTC seconds (`utc_ms / 1_000`) and rejects pre-1970 (`tm_year < 70`) or `> 9999`
/// timestamps fail-closed with [`io::ErrorKind::InvalidInput`].
pub fn utc_ms_to_rtc_time(utc_ms: i64) -> io::Result<RtcTime> {
    if !(RTC_MIN_VALID_UTC_MS..=RTC_MAX_VALID_UTC_MS).contains(&utc_ms) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("utc_ms {utc_ms} outside valid Linux rtc_time range 1970..=9999"),
        ));
    }
    let utc_secs = utc_ms / 1_000;
    let days = utc_secs / 86_400;
    let sec_of_day = (utc_secs % 86_400) as i32;
    let (year, month, day) = civil_from_days(days);
    if !(1970..=9999).contains(&year) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("computed UTC year {year} outside valid rtc_time range 1970..=9999"),
        ));
    }
    let jan1_days = days_from_civil(year, 1, 1);
    let yday = days - jan1_days;
    let wday = (days + 4).rem_euclid(7);
    Ok(RtcTime {
        tm_sec: sec_of_day % 60,
        tm_min: (sec_of_day / 60) % 60,
        tm_hour: sec_of_day / 3_600,
        tm_mday: day as libc::c_int,
        tm_mon: (month - 1) as libc::c_int,
        tm_year: (year - 1900) as libc::c_int,
        tm_wday: wday as libc::c_int,
        tm_yday: yday as libc::c_int,
        tm_isdst: 0,
    })
}

/// Read current host/CMU `SystemTime::now()` as signed Unix epoch milliseconds (read-only).
pub fn current_system_time_utc_ms() -> Option<i64> {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).ok(),
        Err(e) => i64::try_from(e.duration().as_millis())
            .ok()
            .and_then(i64::checked_neg),
    }
}

/// Abstraction over OS wall-clock & `/dev/rtc0` mutation so tests and simulators stay 100% pure.
pub trait SystemClockSink {
    /// Returns `true` when this sink actually writes `CLOCK_REALTIME` and `/dev/rtc0`.
    fn is_hardware_live(&self) -> bool;
    /// Current system wall clock in signed UTC milliseconds.
    fn current_system_utc_ms(&self) -> Option<i64>;
    /// Step system `CLOCK_REALTIME` to `utc_ms`.
    fn set_system_clock_utc_ms(&mut self, utc_ms: i64) -> io::Result<()>;
    /// Write broken-down UTC time to hardware RTC (`/dev/rtc0`).
    fn write_rtc_utc(&mut self, rtc: RtcTime) -> io::Result<()>;
}

/// Read-only sink for macOS, non-root Linux, `mzd-vm`, virtual DRM, and tests.
///
/// Guarantees host/CI `CLOCK_REALTIME` and `/dev/rtc0` are never mutated.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSystemClockSink;

impl SystemClockSink for NoopSystemClockSink {
    fn is_hardware_live(&self) -> bool {
        false
    }

    fn current_system_utc_ms(&self) -> Option<i64> {
        current_system_time_utc_ms()
    }

    fn set_system_clock_utc_ms(&mut self, _utc_ms: i64) -> io::Result<()> {
        Ok(())
    }

    fn write_rtc_utc(&mut self, _rtc: RtcTime) -> io::Result<()> {
        Ok(())
    }
}

/// Live Linux CMU hardware sink calling `clock_settime(CLOCK_REALTIME)` and `RTC_SET_TIME` on
/// `/dev/rtc0`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxSystemClockSink;

impl SystemClockSink for LinuxSystemClockSink {
    fn is_hardware_live(&self) -> bool {
        true
    }

    fn current_system_utc_ms(&self) -> Option<i64> {
        current_system_time_utc_ms()
    }

    fn set_system_clock_utc_ms(&mut self, utc_ms: i64) -> io::Result<()> {
        mzd_protocol::time_helper::set_system_clock_utc_ms(utc_ms)
    }

    fn write_rtc_utc(&mut self, rtc: RtcTime) -> io::Result<()> {
        write_rtc_device(Path::new(RTC0_DEV_PATH), rtc)
    }
}

#[cfg(target_os = "linux")]
fn write_rtc_device(path: &Path, rtc: RtcTime) -> io::Result<()> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    use std::os::unix::io::AsRawFd;

    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.file_type().is_char_device() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing RTC_SET_TIME on non-character device {}",
                path.display()
            ),
        ));
    }
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), RTC_SET_TIME, &rtc) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn write_rtc_device(_path: &Path, _rtc: RtcTime) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "RTC_SET_TIME requires Linux /dev/rtc0",
    ))
}

/// Static dispatch wrapper selecting [`LinuxSystemClockSink`] on real CMU hardware and
/// [`NoopSystemClockSink`] everywhere else (zero heap allocation).
#[derive(Debug, Clone, Copy)]
pub enum RuntimeClockSink {
    Linux(LinuxSystemClockSink),
    Noop(NoopSystemClockSink),
}

impl SystemClockSink for RuntimeClockSink {
    fn is_hardware_live(&self) -> bool {
        match self {
            Self::Linux(s) => s.is_hardware_live(),
            Self::Noop(s) => s.is_hardware_live(),
        }
    }

    fn current_system_utc_ms(&self) -> Option<i64> {
        match self {
            Self::Linux(s) => s.current_system_utc_ms(),
            Self::Noop(s) => s.current_system_utc_ms(),
        }
    }

    fn set_system_clock_utc_ms(&mut self, utc_ms: i64) -> io::Result<()> {
        match self {
            Self::Linux(s) => s.set_system_clock_utc_ms(utc_ms),
            Self::Noop(s) => s.set_system_clock_utc_ms(utc_ms),
        }
    }

    fn write_rtc_utc(&mut self, rtc: RtcTime) -> io::Result<()> {
        match self {
            Self::Linux(s) => s.write_rtc_utc(rtc),
            Self::Noop(s) => s.write_rtc_utc(rtc),
        }
    }
}

#[cfg(unix)]
fn current_euid_is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn current_euid_is_root() -> bool {
    false
}

/// Pure testable gate deciding whether live Linux `CLOCK_REALTIME` & `/dev/rtc0` writes are armed.
pub fn is_real_cmu_clock_sync_env_with(
    is_linux_non_test: bool,
    is_root: bool,
    run_dir: &Path,
    sim_display_shm: Option<&str>,
    drm_device: Option<&str>,
) -> bool {
    is_linux_non_test
        && is_root
        && run_dir == Path::new("/run/mzd")
        && sim_display_shm.is_none_or(str::is_empty)
        && !drm_device.is_some_and(|v| v.starts_with("virtual:"))
}

/// Returns `true` strictly on real Linux CMU hardware running as root against `/run/mzd` outside
/// simulators and unit tests.
pub fn is_real_cmu_clock_sync_env(run_dir: &Path) -> bool {
    let sim_display_shm =
        std::env::var_os("MZD_SIM_DISPLAY_SHM").map(|v| v.to_string_lossy().into_owned());
    let drm_device = std::env::var_os("MZD_DRM_DEVICE").and_then(|v| v.into_string().ok());
    is_real_cmu_clock_sync_env_with(
        cfg!(all(target_os = "linux", not(test))),
        current_euid_is_root(),
        run_dir,
        sim_display_shm.as_deref(),
        drm_device.as_deref(),
    )
}
