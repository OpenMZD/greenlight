// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and HTTP integration tests for fail-closed WL1285Q Multi-Role `scan0` detection,
//! `iw scan` RSSI/security/AP-exclusion parsing, unconditional RAII `scan0` teardown, and
//! concurrent `/api/wifi/scan` serialization.

use flate2::read::GzDecoder;
use greenlight_sync::{
    CONCURRENT_24GHZ_SCAN_FREQS_MHZ, CONCURRENT_CHANNEL_SCAN_TIMEOUT, CONCURRENT_SCAN_TIMEOUT,
    CompanionStatusSnapshot, DEFAULT_CONCURRENT_SCAN_VIF, ScannedWifiNetwork, SetupServerConfig,
    SetupServerHandle, WifiScanBackend, WifiScanMode, WifiScanOutcome, WifiScanSecurity,
    build_iw_scan_args, is_wl128x_multi_role_available_at, parse_iw_scan_networks_excluding,
    parse_iw_scan_ssids, scan_nearby_networks_with_backend,
};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = PathBuf::from(format!("/tmp/gl-scan0-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanOp {
    DelVif(String),
    AddManagedVif(String, String),
    LinkUp(String),
    LinkDown(String),
    IwScan {
        iface: String,
        freqs_mhz: Vec<u16>,
        flush: bool,
    },
}

struct MockScanBackend {
    ops: Mutex<Vec<ScanOp>>,
    fail_add: Option<String>,
    fail_link_up: Option<String>,
    fail_scan: Option<String>,
    panic_in_scan: bool,
    scan_output: String,
    hold_scan_until: Option<Arc<AtomicBool>>,
    scan_entered: Option<Arc<AtomicBool>>,
}

impl Default for MockScanBackend {
    fn default() -> Self {
        Self {
            ops: Mutex::new(Vec::new()),
            fail_add: None,
            fail_link_up: None,
            fail_scan: None,
            panic_in_scan: false,
            scan_output: String::new(),
            hold_scan_until: None,
            scan_entered: None,
        }
    }
}

impl MockScanBackend {
    fn ops(&self) -> Vec<ScanOp> {
        self.ops.lock().unwrap().clone()
    }
}

impl WifiScanBackend for MockScanBackend {
    fn del_vif(&self, scan_vif: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::DelVif(scan_vif.to_string()));
        Ok(())
    }

    fn add_managed_vif(&self, ap_iface: &str, scan_vif: &str) -> Result<(), String> {
        self.ops.lock().unwrap().push(ScanOp::AddManagedVif(
            ap_iface.to_string(),
            scan_vif.to_string(),
        ));
        if let Some(ref e) = self.fail_add {
            return Err(e.clone());
        }
        Ok(())
    }

    fn link_up(&self, scan_vif: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::LinkUp(scan_vif.to_string()));
        if let Some(ref e) = self.fail_link_up {
            return Err(e.clone());
        }
        Ok(())
    }

    fn link_down(&self, scan_vif: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::LinkDown(scan_vif.to_string()));
        Ok(())
    }

    fn run_iw_scan(
        &self,
        iface: &str,
        freqs_mhz: &[u16],
        flush: bool,
        _timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        self.ops.lock().unwrap().push(ScanOp::IwScan {
            iface: iface.to_string(),
            freqs_mhz: freqs_mhz.to_vec(),
            flush,
        });
        if let Some(ref entered) = self.scan_entered {
            entered.store(true, Ordering::Release);
        }
        if self.panic_in_scan {
            panic!("simulated panic during iw scan");
        }
        if let Some(ref hold) = self.hold_scan_until {
            let dl = Instant::now() + Duration::from_secs(3);
            while !hold.load(Ordering::Acquire) && Instant::now() < dl {
                if cancel.load(Ordering::Acquire) {
                    return Err("Scan cancelled".to_string());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        if cancel.load(Ordering::Acquire) {
            return Err("Scan cancelled".to_string());
        }
        if let Some(ref e) = self.fail_scan {
            return Err(e.clone());
        }
        Ok(self.scan_output.clone())
    }
}

const SAMPLE_IW_SCAN: &str = "\
BSS aa:bb:cc:dd:ee:01(on scan0)
\tfreq: 2437
\tcapability: ESS Privacy ShortSlotTime (0x0431)
\tsignal: -44.00 dBm
\tSSID: HomeFiber
\tRSN:\t * Version: 1
\t\t * Group cipher: CCMP
\t\t * Pairwise ciphers: CCMP
\t\t * Authentication suites: SAE PSK
BSS aa:bb:cc:dd:ee:02(on scan0)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -49.00 dBm
\tSSID: \\xf0\\x9f\\x8d\\x82
BSS aa:bb:cc:dd:ee:03(on scan0)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -58.00 dBm
\tSSID: Corp-8021X
\tRSN:\t * Version: 1
\t\t * Authentication suites: IEEE 802.1X
BSS aa:bb:cc:dd:ee:04(on scan0)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -63.00 dBm
\tSSID: GarageNet
\tRSN:\t * Version: 1
\t\t * Authentication suites: PSK
BSS aa:bb:cc:dd:ee:05(on scan0)
\tfreq: 2437
\tcapability: ESS Privacy (0x0011)
\tsignal: -81.00 dBm
\tSSID: GarageNet
\tRSN:\t * Version: 1
\t\t * Authentication suites: PSK
BSS aa:bb:cc:dd:ee:06(on scan0)
\tfreq: 2462
\tcapability: ESS ShortSlotTime (0x0401)
\tsignal: -70.00 dBm
\tSSID: CoffeeGuest
BSS aa:bb:cc:dd:ee:07(on scan0)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -30.00 dBm
\tSSID: MZD-AP
BSS aa:bb:cc:dd:ee:08(on scan0)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -31.00 dBm
\tSSID: Mazda3-Live-AP
BSS aa:bb:cc:dd:ee:09(on scan0)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -40.00 dBm
\tSSID: 
BSS aa:bb:cc:dd:ee:0a(on scan0)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -41.00 dBm
\tSSID: \\x00\\x00\\x00\\x00
BSS aa:bb:cc:dd:ee:0b(on scan0)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -42.00 dBm
\tSSID:    
";

fn raw_http_bytes(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(req).unwrap();
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&buf[..sep]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, buf[sep + 4..].to_vec())
}

#[test]
fn wl128x_multi_role_detection_is_strictly_fail_closed() {
    let td = TempDir::new("mr-det");
    let prefer_mr = td.path().join("prefer_mr");
    let fw_bin = td.path().join("wl128x-fw-5-mr.bin");

    // 1. Both missing -> false (older mzd-kit <= 0.4.5)
    assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));

    // 2. Non-empty firmware without prefer_mr -> false
    fs::write(&fw_bin, b"MR_FW_BLOB").unwrap();
    assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));

    // 3. prefer_mr = N / 0 / empty -> false
    for bad in ["N\n", "0\n", "", "false\n"] {
        fs::write(&prefer_mr, bad).unwrap();
        assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));
    }

    // 4. prefer_mr = Y with missing, empty, or directory firmware -> false
    fs::write(&prefer_mr, "Y\n").unwrap();
    fs::remove_file(&fw_bin).unwrap();
    assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));
    fs::write(&fw_bin, b"").unwrap();
    assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));
    fs::remove_file(&fw_bin).unwrap();
    fs::create_dir_all(&fw_bin).unwrap();
    assert!(!is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));
    fs::remove_dir(&fw_bin).unwrap();

    // 5. Non-empty firmware + prefer_mr = Y / y / 1 -> true (mzd-kit >= 0.4.6)
    fs::write(&fw_bin, b"MR_FW_BLOB").unwrap();
    for good in ["Y\n", "y\n", "1\n", " 1 "] {
        fs::write(&prefer_mr, good).unwrap();
        assert!(is_wl128x_multi_role_available_at(&prefer_mr, &fw_bin));
    }
}

#[test]
fn iw_scan_parser_classifies_security_sorts_rssi_dedups_and_excludes_ap_and_hidden() {
    let nets = parse_iw_scan_networks_excluding(SAMPLE_IW_SCAN, &["Mazda3-Live-AP"]);
    assert_eq!(
        nets,
        vec![
            ScannedWifiNetwork {
                ssid: "HomeFiber".to_string(),
                rssi_dbm: -44,
                security: WifiScanSecurity::Wpa3,
            },
            ScannedWifiNetwork {
                ssid: "🍂".to_string(),
                rssi_dbm: -49,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "Corp-8021X".to_string(),
                rssi_dbm: -58,
                security: WifiScanSecurity::Enterprise,
            },
            ScannedWifiNetwork {
                ssid: "GarageNet".to_string(),
                rssi_dbm: -63,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "CoffeeGuest".to_string(),
                rssi_dbm: -70,
                security: WifiScanSecurity::Open,
            },
        ]
    );
    assert_eq!(WifiScanSecurity::Wpa3.label(), "WPA3");
    assert_eq!(WifiScanSecurity::Wpa2.label(), "WPA2");
    assert_eq!(WifiScanSecurity::Enterprise.label(), "802.1X");
    assert_eq!(WifiScanSecurity::Open.label(), "Open");
    assert_eq!(WifiScanSecurity::Wpa3.auth_type_hint(), "wpa_psk");
    assert_eq!(WifiScanSecurity::Enterprise.auth_type_hint(), "eap_peap");

    let flat = parse_iw_scan_ssids(SAMPLE_IW_SCAN);
    assert!(flat.contains(&"Mazda3-Live-AP".to_string()));
    assert!(!flat.contains(&"MZD-AP".to_string()));
}

#[test]
fn iw_scan_parser_handles_bss_load_ie_owe_nonfinite_rssi_and_outer_spaces() {
    // Realistic UniFi/Cisco/Eero `iw dev scan0 scan` output with IE 11 (`\tBSS Load:`) and
    // IE 90 (`\tBSS Max Idle Period:`) between `\tSSID:` and `\tRSN:`, RFC 8110 OWE Enhanced Open,
    // non-finite/out-of-range RSSI strings, and intentional leading/trailing spaces in SSIDs.
    let raw = concat!(
        "BSS 10:20:30:40:50:01(on scan0)\r\n",
        "\tfreq: 2437\r\n",
        "\tcapability: ESS Privacy ShortSlotTime (0x0431)\r\n",
        "\tsignal: -46.40 dBm\r\n",
        "\tSSID: UniFi-WPA3\r\n",
        "\tBSS Load:\r\n",
        "\t\t * station count: 4\r\n",
        "\t\t * channel utilisation: 35/255\r\n",
        "\t\t * available admission capacity: 31250 [*32us]\r\n",
        "\tRSN:\t * Version: 1\r\n",
        "\t\t * Group cipher: CCMP\r\n",
        "\t\t * Pairwise ciphers: CCMP\r\n",
        "\t\t * Authentication suites: SAE PSK\r\n",
        "\tBSS Max Idle Period:\r\n",
        "\t\t * idle period: 300\r\n",
        "BSS 10:20:30:40:50:02(on scan0)\n",
        "\tfreq: 2412\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -52.00 dBm\n",
        "\tSSID: Corp-Radius\n",
        "\tBSS Load:\n",
        "\t\t * station count: 12\n",
        "\tBSS Max Idle Period:\n",
        "\t\t * idle period: 600\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: IEEE 802.1X\n",
        "BSS 10:20:30:40:50:03(on scan0)\n",
        "\tfreq: 2462\n",
        "\tcapability: ESS Privacy (0x0431)\n",
        "\tsignal: -55.00 dBm\n",
        "\tSSID: Coffee-OWE\n",
        "\tBSS Load:\n",
        "\t\t * station count: 2\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Group cipher: CCMP\n",
        "\t\t * Pairwise ciphers: CCMP\n",
        "\t\t * Authentication suites: OWE\n",
        "BSS 10:20:30:40:50:04(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -60.00 dBm\n",
        "\tSSID:  LeadingSpace\r\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:05(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -61.00 dBm\n",
        "\tSSID: TrailingSpace \r\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:06(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: NaN dBm\n",
        "\tSSID: NanRssiNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:07(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: inf dBm\n",
        "\tSSID: InfRssiNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:08(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -150.0 dBm\n",
        "\tSSID: WeakClampedNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:09(on scan0)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -40.00 dBm\n",
        "\tSSID:    \n",
    );

    let nets = parse_iw_scan_networks_excluding(raw, &[]);
    assert_eq!(
        nets,
        vec![
            ScannedWifiNetwork {
                ssid: "UniFi-WPA3".to_string(),
                rssi_dbm: -46,
                security: WifiScanSecurity::Wpa3,
            },
            ScannedWifiNetwork {
                ssid: "Corp-Radius".to_string(),
                rssi_dbm: -52,
                security: WifiScanSecurity::Enterprise,
            },
            ScannedWifiNetwork {
                ssid: "Coffee-OWE".to_string(),
                rssi_dbm: -55,
                security: WifiScanSecurity::Open,
            },
            ScannedWifiNetwork {
                ssid: " LeadingSpace".to_string(),
                rssi_dbm: -60,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "TrailingSpace ".to_string(),
                rssi_dbm: -61,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "InfRssiNet".to_string(),
                rssi_dbm: -100,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "NanRssiNet".to_string(),
                rssi_dbm: -100,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "WeakClampedNet".to_string(),
                rssi_dbm: -120,
                security: WifiScanSecurity::Wpa2,
            },
        ]
    );
}

#[test]
fn scan0_raii_teardown_runs_unconditionally_on_success_errors_cancel_and_panic() {
    let mode = WifiScanMode::ConcurrentMultiRoleVif {
        ap_iface: "wlan0".to_string(),
        scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
    };
    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());

    // 1. Success path: cleans stale scan0, adds scan0, brings up, runs 11 single-channel 2.4 GHz
    //    active scans with flush (2412..=2462 step 5), and tears down scan0 once on exit.
    let ok_be = MockScanBackend {
        scan_output: SAMPLE_IW_SCAN.to_string(),
        ..MockScanBackend::default()
    };
    let res = scan_nearby_networks_with_backend(&ok_be, &mode, &["Mazda3-Live-AP"], &cancel, &lock);
    assert!(matches!(res, WifiScanOutcome::Ok(ref v) if v.len() == 5));
    let mut expected_ops = vec![
        ScanOp::LinkDown("scan0".into()),
        ScanOp::DelVif("scan0".into()),
        ScanOp::AddManagedVif("wlan0".into(), "scan0".into()),
        ScanOp::LinkUp("scan0".into()),
    ];
    for &freq in CONCURRENT_24GHZ_SCAN_FREQS_MHZ {
        expected_ops.push(ScanOp::IwScan {
            iface: "scan0".into(),
            freqs_mhz: vec![freq],
            flush: true,
        });
    }
    expected_ops.push(ScanOp::LinkDown("scan0".into()));
    expected_ops.push(ScanOp::DelVif("scan0".into()));
    assert_eq!(ok_be.ops(), expected_ops);

    // Exact iw argv order: single-channel `dev scan0 scan freq <mhz> flush` vs full-band `dev wlan1 scan`
    assert_eq!(
        build_iw_scan_args("scan0", &[2437], true),
        vec!["dev", "scan0", "scan", "freq", "2437", "flush"]
    );
    assert_eq!(
        build_iw_scan_args("wlan1", &[], false),
        vec!["dev", "wlan1", "scan"]
    );

    // 2. Failure on link_up STILL deletes scan0 via RAII Drop guard (never touches wlan0!)
    let up_fail_be = MockScanBackend {
        fail_link_up: Some("link up failed".into()),
        ..MockScanBackend::default()
    };
    let res_up = scan_nearby_networks_with_backend(&up_fail_be, &mode, &[], &cancel, &lock);
    assert!(matches!(res_up, WifiScanOutcome::Failed(_)));
    let ops = up_fail_be.ops();
    assert_eq!(ops.last(), Some(&ScanOp::DelVif("scan0".into())));
    assert!(!ops.contains(&ScanOp::LinkDown("wlan0".into())));
    assert!(!ops.contains(&ScanOp::DelVif("wlan0".into())));

    // 3. Failure/timeout on iw scan STILL tears down scan0
    let scan_fail_be = MockScanBackend {
        fail_scan: Some("Wi-Fi scan timed out".into()),
        ..MockScanBackend::default()
    };
    let res_to = scan_nearby_networks_with_backend(&scan_fail_be, &mode, &[], &cancel, &lock);
    assert_eq!(
        res_to,
        WifiScanOutcome::Failed("Wi-Fi scan timed out".into())
    );
    assert_eq!(
        scan_fail_be.ops().last(),
        Some(&ScanOp::DelVif("scan0".into()))
    );

    // 4. Panic mid-scan STILL tears down scan0 during stack unwinding
    let panic_be = MockScanBackend {
        panic_in_scan: true,
        ..MockScanBackend::default()
    };
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = scan_nearby_networks_with_backend(&panic_be, &mode, &[], &cancel, &lock);
    }));
    assert!(caught.is_err());
    assert_eq!(panic_be.ops().last(), Some(&ScanOp::DelVif("scan0".into())));

    // 5. Refuses scan_vif == ap_iface fail-closed without touching wlan0
    let same_mode = WifiScanMode::ConcurrentMultiRoleVif {
        ap_iface: "wlan0".into(),
        scan_vif: "wlan0".into(),
    };
    let guard_be = MockScanBackend::default();
    let res_same = scan_nearby_networks_with_backend(&guard_be, &same_mode, &[], &cancel, &lock);
    assert!(matches!(res_same, WifiScanOutcome::Failed(_)));
    assert!(guard_be.ops().is_empty());
}

#[test]
fn scan0_per_channel_loop_merges_dedups_tolerates_partial_error_and_aborts_on_cancel() {
    struct PerChannelBackend {
        ops: Mutex<Vec<u16>>,
        cancel_after_ch: Option<(u16, Arc<AtomicBool>)>,
        fail_ch: Option<u16>,
    }
    impl WifiScanBackend for PerChannelBackend {
        fn del_vif(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn add_managed_vif(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn link_up(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn link_down(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn run_iw_scan(
            &self,
            _: &str,
            freqs_mhz: &[u16],
            flush: bool,
            timeout: Duration,
            _cancel: &AtomicBool,
        ) -> Result<String, String> {
            assert_eq!(freqs_mhz.len(), 1);
            assert!(flush);
            assert!(timeout <= CONCURRENT_CHANNEL_SCAN_TIMEOUT);
            assert!(
                timeout > Duration::from_secs(3),
                "live-CarPlay per-channel scan budget must exceed 2.64 s peak, got {timeout:?}"
            );
            let f = freqs_mhz[0];
            self.ops.lock().unwrap().push(f);
            if let Some((stop_f, ref flag)) = self.cancel_after_ch
                && f == stop_f
            {
                flag.store(true, Ordering::Release);
            }
            if self.fail_ch == Some(f) {
                return Err("transient channel EBUSY".to_string());
            }
            // Deliberately omit trailing newline on 2412 to prove channel join inserts '\n'.
            let out = match f {
                2412 => {
                    "BSS aa:00:00:00:00:01(on scan0)\n\tcapability: ESS Privacy\n\tsignal: -65.00 dBm\n\tSSID: MeshNet\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: PSK"
                }
                2437 => {
                    "BSS aa:00:00:00:00:02(on scan0)\n\tcapability: ESS Privacy\n\tsignal: -48.00 dBm\n\tSSID: MeshNet\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: SAE PSK\n"
                }
                2462 => {
                    "BSS aa:00:00:00:00:03(on scan0)\n\tcapability: ESS\n\tsignal: -55.00 dBm\n\tSSID: GuestOpen\n"
                }
                _ => "",
            };
            Ok(out.to_string())
        }
    }

    let mode = WifiScanMode::ConcurrentMultiRoleVif {
        ap_iface: "wlan0".to_string(),
        scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
    };
    let lock = Mutex::new(());

    // 1. Merges APs across channels 1..=11, dedups MeshNet keeping strongest RSSI + WPA3,
    //    and tolerates a single transient channel error (2442) without dropping discovered APs.
    let cancel = AtomicBool::new(false);
    let be = PerChannelBackend {
        ops: Mutex::new(Vec::new()),
        cancel_after_ch: None,
        fail_ch: Some(2442),
    };
    let res = scan_nearby_networks_with_backend(&be, &mode, &[], &cancel, &lock);
    assert_eq!(
        be.ops.lock().unwrap().as_slice(),
        CONCURRENT_24GHZ_SCAN_FREQS_MHZ
    );
    assert_eq!(
        res,
        WifiScanOutcome::Ok(vec![
            ScannedWifiNetwork {
                ssid: "MeshNet".to_string(),
                rssi_dbm: -48,
                security: WifiScanSecurity::Wpa3,
            },
            ScannedWifiNetwork {
                ssid: "GuestOpen".to_string(),
                rssi_dbm: -55,
                security: WifiScanSecurity::Open,
            },
        ])
    );

    // 2. Cancelling after channel 2 (2417) aborts immediately without scanning channels 3..=11.
    let cancel2 = Arc::new(AtomicBool::new(false));
    let be_cancel = PerChannelBackend {
        ops: Mutex::new(Vec::new()),
        cancel_after_ch: Some((2417, Arc::clone(&cancel2))),
        fail_ch: None,
    };
    let res_cancel = scan_nearby_networks_with_backend(&be_cancel, &mode, &[], &cancel2, &lock);
    assert_eq!(res_cancel, WifiScanOutcome::Cancelled);
    assert_eq!(be_cancel.ops.lock().unwrap().as_slice(), &[2412, 2417]);
}

#[test]
fn scan0_incremental_merge_preserves_high_channel_wpa3_and_8021x_in_dense_rf() {
    struct DenseRfBackend;
    impl WifiScanBackend for DenseRfBackend {
        fn del_vif(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn add_managed_vif(&self, _: &str, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn link_up(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn link_down(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn run_iw_scan(
            &self,
            _: &str,
            freqs_mhz: &[u16],
            _: bool,
            _: Duration,
            _: &AtomicBool,
        ) -> Result<String, String> {
            let f = freqs_mhz[0];
            if f == 2462 {
                // Channel 11 strong WPA3 + 802.1X APs MUST survive dense earlier channels
                // with zero mid-BSS truncation or security downgrade!
                return Ok(concat!(
                    "BSS cc:00:00:00:00:01(on scan0)\n",
                    "\tcapability: ESS Privacy\n",
                    "\tsignal: -38.00 dBm\n",
                    "\tSSID: Ch11-WPA3\n",
                    "\tRSN:\t * Version: 1\n",
                    "\t\t * Authentication suites: SAE PSK\n",
                    "BSS cc:00:00:00:00:02(on scan0)\n",
                    "\tcapability: ESS Privacy\n",
                    "\tsignal: -41.00 dBm\n",
                    "\tSSID: Ch11-Corp8021X\n",
                    "\tRSN:\t * Version: 1\n",
                    "\t\t * Authentication suites: IEEE 802.1X\n",
                )
                .to_string());
            }
            // Channels 1..=10 each emit > 60 KiB of dense neighbor BSSes (> 600 KiB combined)
            let mut out = String::with_capacity(64 * 1024);
            for i in 0..420u16 {
                out.push_str(&format!(
                    "BSS aa:{:02x}:{:02x}:00:{:02x}:{:02x}(on scan0)\n\tcapability: ESS Privacy\n\tsignal: -85.00 dBm\n\tSSID: Dense-{f}-{i:03}\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: IEEE 802.1X\n",
                    (f & 0xff),
                    (f >> 8),
                    (i >> 8),
                    (i & 0xff),
                ));
            }
            Ok(out)
        }
    }

    let mode = WifiScanMode::ConcurrentMultiRoleVif {
        ap_iface: "wlan0".to_string(),
        scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
    };
    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());
    let WifiScanOutcome::Ok(nets) =
        scan_nearby_networks_with_backend(&DenseRfBackend, &mode, &[], &cancel, &lock)
    else {
        panic!("expected Ok outcome in dense RF");
    };
    assert_eq!(nets.len(), 24);
    assert_eq!(
        nets[0],
        ScannedWifiNetwork {
            ssid: "Ch11-WPA3".to_string(),
            rssi_dbm: -38,
            security: WifiScanSecurity::Wpa3,
        }
    );
    assert_eq!(
        nets[1],
        ScannedWifiNetwork {
            ssid: "Ch11-Corp8021X".to_string(),
            rssi_dbm: -41,
            security: WifiScanSecurity::Enterprise,
        }
    );
    assert!(
        nets[2..]
            .iter()
            .all(|n| n.security == WifiScanSecurity::Enterprise),
        "no dense neighbor BSS may be security-downgraded by truncation"
    );
}

#[test]
fn companion_http_scan0_serializes_concurrent_scans_and_serves_polished_ui() {
    let hold = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(MockScanBackend {
        scan_output: SAMPLE_IW_SCAN.to_string(),
        hold_scan_until: Some(Arc::clone(&hold)),
        scan_entered: Some(Arc::clone(&entered)),
        ..MockScanBackend::default()
    });

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            status: CompanionStatusSnapshot {
                wifi_scan_mode: Some(WifiScanMode::ConcurrentMultiRoleVif {
                    ap_iface: "wlan0".to_string(),
                    scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
                }),
                ap_ssid: Some("Mazda3-Live-AP".to_string()),
                ..CompanionStatusSnapshot::default()
            },
            wifi_scan_backend: Some(Arc::clone(&backend) as Arc<dyn WifiScanBackend>),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();

    // 1. UI HTML contains polished iPhone scan controls & zero em-dashes
    let (st_ui, _, body_ui) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\nAccept-Encoding: gzip\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_ui, 200);
    let mut ui_html = String::new();
    GzDecoder::new(&body_ui[..])
        .read_to_string(&mut ui_html)
        .unwrap();
    assert!(ui_html.contains("Scanning nearby Wi-Fi..."));
    assert!(ui_html.contains("scan-row"));
    assert!(ui_html.contains("sec-pill"));
    assert!(ui_html.contains("rssiBars"));
    assert!(ui_html.contains("AbortController"));
    assert!(!ui_html.contains('\u{2014}'));

    // 2. GET /api/state exposes can_scan_wifi: true
    let (st_s, _, body_s) = raw_http_bytes(
        addr,
        format!("GET /api/state HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st_s, 200);
    let st_json: serde_json::Value = serde_json::from_slice(&body_s).unwrap();
    assert_eq!(st_json["can_scan_wifi"], true);

    // 3. Fire scan #1 (blocks inside iw scan), then concurrent scan #2 -> scan #2 gets busy:true!
    let t1 = thread::spawn(move || {
        raw_http_bytes(
            addr,
            format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
        )
    });
    let wait_dl = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::Acquire) && Instant::now() < wait_dl {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(entered.load(Ordering::Acquire));

    let (st2, _, body2) = raw_http_bytes(
        addr,
        format!("GET /api/wifi/scan HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    assert_eq!(st2, 200);
    let j2: serde_json::Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(j2["supported"], true);
    assert_eq!(j2["busy"], true);
    assert!(j2["error"].as_str().unwrap().contains("in progress"));

    // Release scan #1 -> returns rich RSSI-sorted networks with security labels, excluding live AP
    hold.store(true, Ordering::Release);
    let (st1, _, body1) = t1.join().unwrap();
    assert_eq!(st1, 200);
    let j1: serde_json::Value = serde_json::from_slice(&body1).unwrap();
    assert_eq!(j1["supported"], true);
    assert_eq!(j1["busy"], false);
    assert_eq!(j1["ssids"][0], "HomeFiber");
    assert_eq!(j1["networks"][0]["security"], "wpa3");
    assert_eq!(j1["networks"][0]["security_label"], "WPA3");
    assert_eq!(j1["networks"][0]["auth_type"], "wpa_psk");
    assert_eq!(j1["networks"][2]["ssid"], "Corp-8021X");
    assert_eq!(j1["networks"][2]["security_label"], "802.1X");
    assert_eq!(j1["networks"][2]["auth_type"], "eap_peap");
    assert!(
        !j1["ssids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "Mazda3-Live-AP" || v == "MZD-AP")
    );
    // Only ONE scan0 creation/deletion cycle ran across both concurrent HTTP requests!
    let ops = backend.ops();
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, ScanOp::AddManagedVif(_, _)))
            .count(),
        1
    );
    assert_eq!(ops.last(), Some(&ScanOp::DelVif("scan0".into())));
    srv.shutdown();
}

#[test]
fn scan0_live_carplay_timeout_chain_agrees_across_server_and_ui() {
    assert_eq!(CONCURRENT_CHANNEL_SCAN_TIMEOUT, Duration::from_secs(4));
    assert_eq!(CONCURRENT_SCAN_TIMEOUT, Duration::from_secs(18));
    assert!(CONCURRENT_SCAN_TIMEOUT > CONCURRENT_CHANNEL_SCAN_TIMEOUT);

    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (st_ui, _, body_ui) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    srv.shutdown();
    assert_eq!(st_ui, 200);
    let ui_html = String::from_utf8(body_ui).unwrap();

    let js_timeout_ms: u64 = ui_html
        .split("const SCAN_TIMEOUT_MS=")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .and_then(|num| num.trim().parse().ok())
        .expect("companion UI must declare numeric SCAN_TIMEOUT_MS");
    assert!(
        Duration::from_millis(js_timeout_ms) >= CONCURRENT_SCAN_TIMEOUT + Duration::from_secs(5),
        "JS client scan timeout ({js_timeout_ms} ms) must exceed server CONCURRENT_SCAN_TIMEOUT ({CONCURRENT_SCAN_TIMEOUT:?}) with teardown margin"
    );
    assert!(ui_html.contains("clearTimeout("));
    assert!(ui_html.contains("Wi-Fi scan timed out."));
}
