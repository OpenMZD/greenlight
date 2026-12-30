// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and HTTP integration tests for fail-closed WL1285Q Multi-Role `scan0` detection,
//! `iw scan` RSSI/security/AP-exclusion parsing, unconditional RAII `scan0` teardown, and
//! concurrent `/api/wifi/scan` serialization.

use flate2::read::GzDecoder;
use greenlight_sync::{
    CONCURRENT_24GHZ_SCAN_FREQS_MHZ, CONCURRENT_CHANNEL_SCAN_TIMEOUT, CONCURRENT_SCAN_PASSES,
    CONCURRENT_SCAN_TIMEOUT, CompanionStatusSnapshot, DEFAULT_CONCURRENT_SCAN_VIF, IW_EXIT_EBUSY,
    IW_EXIT_ENOENT, SCAN_ABORT_TIMEOUT, ScannedWifiNetwork, SetupServerConfig, SetupServerHandle,
    WifiScanBackend, WifiScanMode, WifiScanOutcome, WifiScanSecurity, build_iw_scan_abort_args,
    build_iw_scan_args, classify_iw_scan_abort_exit, is_wl128x_multi_role_available_at,
    parse_iw_scan_networks_excluding, parse_iw_scan_ssids, scan_nearby_networks_with_backend,
    scan_nearby_networks_with_backend_timeout,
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
    AbortScan(String),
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

    fn abort_scan(&self, iface: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::AbortScan(iface.to_string()));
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

    // 1. Success path: cleans stale scan0, adds scan0, brings up, runs 4 sequential passes of
    //    11 single-channel 2.4 GHz active scans with flush (2412..=2462 step 5), and tears down
    //    scan0 once on exit.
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
    for _ in 0..CONCURRENT_SCAN_PASSES {
        for &freq in CONCURRENT_24GHZ_SCAN_FREQS_MHZ {
            expected_ops.push(ScanOp::IwScan {
                iface: "scan0".into(),
                freqs_mhz: vec![freq],
                flush: true,
            });
        }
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
    assert!(
        scan_fail_be
            .ops()
            .contains(&ScanOp::AbortScan("scan0".into()))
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
                return Err("transient channel error (EIO)".to_string());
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
    let expected_freqs: Vec<u16> = (0..CONCURRENT_SCAN_PASSES)
        .flat_map(|_| CONCURRENT_24GHZ_SCAN_FREQS_MHZ.iter().copied())
        .collect();
    assert_eq!(be.ops.lock().unwrap().as_slice(), expected_freqs.as_slice());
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
    assert!(ui_html.contains("Scanning nearby 2.4 GHz networks..."));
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

type ScriptedScanFn =
    Box<dyn Fn(&str, &[u16], usize, &AtomicBool) -> Result<String, String> + Send + Sync>;

struct ScriptedScanBackend {
    ops: Mutex<Vec<ScanOp>>,
    scan_calls: Mutex<usize>,
    fail_abort: Option<String>,
    on_scan: ScriptedScanFn,
}

impl ScriptedScanBackend {
    fn new<F>(fail_abort: Option<String>, f: F) -> Self
    where
        F: Fn(&str, &[u16], usize, &AtomicBool) -> Result<String, String> + Send + Sync + 'static,
    {
        Self {
            ops: Mutex::new(Vec::new()),
            scan_calls: Mutex::new(0),
            fail_abort,
            on_scan: Box::new(f),
        }
    }

    fn ops(&self) -> Vec<ScanOp> {
        self.ops.lock().unwrap().clone()
    }
}

impl WifiScanBackend for ScriptedScanBackend {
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
        Ok(())
    }
    fn link_up(&self, scan_vif: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::LinkUp(scan_vif.to_string()));
        Ok(())
    }
    fn link_down(&self, scan_vif: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::LinkDown(scan_vif.to_string()));
        Ok(())
    }
    fn abort_scan(&self, iface: &str) -> Result<(), String> {
        self.ops
            .lock()
            .unwrap()
            .push(ScanOp::AbortScan(iface.to_string()));
        if let Some(ref e) = self.fail_abort {
            return Err(e.clone());
        }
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
        let call_idx = {
            let mut n = self.scan_calls.lock().unwrap();
            let cur = *n;
            *n += 1;
            cur
        };
        (self.on_scan)(iface, freqs_mhz, call_idx, cancel)
    }
}

fn scan0_mode() -> WifiScanMode {
    WifiScanMode::ConcurrentMultiRoleVif {
        ap_iface: "wlan0".to_string(),
        scan_vif: DEFAULT_CONCURRENT_SCAN_VIF.to_string(),
    }
}

fn single_bss(ssid: &str, signal_dbm: i32) -> String {
    format!(
        "BSS aa:00:00:00:00:01(on scan0)\n\tcapability: ESS Privacy\n\tsignal: {signal_dbm}.00 dBm\n\tSSID: {ssid}\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: PSK\n"
    )
}

#[test]
fn scan0_timeout_aborts_kernel_and_surfaces_error_on_empty_ch1_plus_ebusy() {
    assert_eq!(
        build_iw_scan_abort_args("scan0"),
        vec!["dev", "scan0", "scan", "abort"]
    );
    assert_eq!(SCAN_ABORT_TIMEOUT, Duration::from_millis(500));

    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());

    // 1. Live-bench failure sequence: Ch 1 empty Ok(""), Ch 2 stalls -> timeout -> abort_scan,
    //    Ch 3 returns exit status 240 (-EBUSY). Must bail early without burning Ch 4..11, tear
    //    down scan0, and return Failed("Wi-Fi scan timed out") instead of silent Ok([]).
    let be_stuck = ScriptedScanBackend::new(None, |_iface, freqs, _idx, _c| match freqs[0] {
        2412 => Ok(String::new()),
        2417 => Err("Wi-Fi scan timed out".to_string()),
        _ => Err("Wi-Fi scan busy (exit status: 240)".to_string()),
    });
    let res = scan_nearby_networks_with_backend(&be_stuck, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(res, WifiScanOutcome::Failed("Wi-Fi scan timed out".into()));
    let ops = be_stuck.ops();
    let scanned_freqs: Vec<u16> = ops
        .iter()
        .filter_map(|op| match op {
            ScanOp::IwScan { freqs_mhz, .. } => Some(freqs_mhz[0]),
            _ => None,
        })
        .collect();
    assert_eq!(scanned_freqs, vec![2412, 2417, 2422]);
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, ScanOp::AbortScan(s) if s == "scan0"))
            .count(),
        1
    );
    assert_eq!(ops.last(), Some(&ScanOp::DelVif("scan0".into())));

    // 2. If abort_scan itself fails after Ch 2 timeout, bail immediately (never call Ch 3..11)
    //    and return Failed rather than silent Ok([]).
    let be_abort_fail = ScriptedScanBackend::new(
        Some("iw timed out".to_string()),
        |_iface, freqs, _idx, _c| {
            if freqs[0] == 2417 {
                Err("Wi-Fi scan timed out".to_string())
            } else {
                Ok(String::new())
            }
        },
    );
    let res_af =
        scan_nearby_networks_with_backend(&be_abort_fail, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_af,
        WifiScanOutcome::Failed("Wi-Fi scan timed out".into())
    );
    let freqs_af: Vec<u16> = be_abort_fail
        .ops()
        .iter()
        .filter_map(|op| match op {
            ScanOp::IwScan { freqs_mhz, .. } => Some(freqs_mhz[0]),
            _ => None,
        })
        .collect();
    assert_eq!(freqs_af, vec![2412, 2417]);
    assert_eq!(
        be_abort_fail.ops().last(),
        Some(&ScanOp::DelVif("scan0".into()))
    );
}

#[test]
fn scan0_timeout_abort_recovery_partial_results_and_genuine_empty_sweep() {
    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());

    // 1. Ch 1 empty, Ch 2 times out -> abort_scan clears kernel scan -> Ch 6 discovers Plebeian.
    let be_recover = ScriptedScanBackend::new(None, |_iface, freqs, _idx, _c| match freqs[0] {
        2417 => Err("Wi-Fi scan timed out".to_string()),
        2437 => Ok(single_bss("Plebeian", -51)),
        _ => Ok(String::new()),
    });
    let res_rec =
        scan_nearby_networks_with_backend(&be_recover, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_rec,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "Plebeian".into(),
            rssi_dbm: -51,
            security: WifiScanSecurity::Wpa2,
        }])
    );
    assert!(
        be_recover
            .ops()
            .contains(&ScanOp::AbortScan("scan0".into()))
    );

    // 2. Ch 1 discovers HomeFiber BEFORE Ch 2 times out and Ch 3 hits -EBUSY: preserves
    //    real partial SSIDs while still bailing early and tearing down scan0.
    let be_partial = ScriptedScanBackend::new(None, |_iface, freqs, _idx, _c| match freqs[0] {
        2412 => Ok(single_bss("HomeFiber", -44)),
        2417 => Err("Wi-Fi scan timed out".to_string()),
        _ => Err("Wi-Fi scan failed (exit status: 240)".to_string()),
    });
    let res_part =
        scan_nearby_networks_with_backend(&be_partial, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_part,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "HomeFiber".into(),
            rssi_dbm: -44,
            security: WifiScanSecurity::Wpa2,
        }])
    );
    let part_freqs: Vec<u16> = be_partial
        .ops()
        .iter()
        .filter_map(|op| match op {
            ScanOp::IwScan { freqs_mhz, .. } => Some(freqs_mhz[0]),
            _ => None,
        })
        .collect();
    assert_eq!(part_freqs, vec![2412, 2417, 2422]);

    // 3. Genuine empty RF (11/11 clean channels, only excluded live AP visible) returns Ok([]).
    let be_empty = ScriptedScanBackend::new(None, |_iface, freqs, _idx, _c| {
        if freqs[0] == 2437 {
            Ok(single_bss("Mazda3-Live-AP", -30))
        } else {
            Ok(String::new())
        }
    });
    let res_empty = scan_nearby_networks_with_backend(
        &be_empty,
        &scan0_mode(),
        &["Mazda3-Live-AP"],
        &cancel,
        &lock,
    );
    assert_eq!(res_empty, WifiScanOutcome::Ok(Vec::new()));
}

#[test]
fn scan0_ebusy_exit_240_aborts_and_retries_once_or_fails_loudly() {
    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());

    // 1. Transient single -EBUSY on Ch 6 (2437) triggers abort_scan + single retry that succeeds.
    let seen_2437 = Arc::new(AtomicBool::new(false));
    let seen_c = Arc::clone(&seen_2437);
    let be_retry_ok = ScriptedScanBackend::new(None, move |_iface, freqs, _idx, _c| {
        if freqs[0] == 2437 {
            if !seen_c.swap(true, Ordering::AcqRel) {
                return Err("Wi-Fi scan busy (exit status: 240)".to_string());
            }
            return Ok(single_bss("GarageNet", -62));
        }
        Ok(String::new())
    });
    let res_ok =
        scan_nearby_networks_with_backend(&be_retry_ok, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_ok,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "GarageNet".into(),
            rssi_dbm: -62,
            security: WifiScanSecurity::Wpa2,
        }])
    );
    assert_eq!(
        be_retry_ok
            .ops()
            .iter()
            .filter(|op| matches!(op, ScanOp::AbortScan(s) if s == "scan0"))
            .count(),
        1
    );

    // 2. Persistent -EBUSY after empty Ch 1: aborts once, retries Ch 2 once, bails early without
    //    burning Ch 3..11, tears down scan0, and returns Failed (never silent Ok([])).
    let be_retry_fail = ScriptedScanBackend::new(None, |_iface, freqs, _idx, _c| match freqs[0] {
        2412 => Ok(String::new()),
        _ => Err("Wi-Fi scan busy (exit status: 240)".to_string()),
    });
    let res_fail =
        scan_nearby_networks_with_backend(&be_retry_fail, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_fail,
        WifiScanOutcome::Failed("Wi-Fi scan busy (exit status: 240)".into())
    );
    let freqs: Vec<u16> = be_retry_fail
        .ops()
        .iter()
        .filter_map(|op| match op {
            ScanOp::IwScan { freqs_mhz, .. } => Some(freqs_mhz[0]),
            _ => None,
        })
        .collect();
    assert_eq!(freqs, vec![2412, 2417, 2417]);
    assert_eq!(
        be_retry_fail.ops().last(),
        Some(&ScanOp::DelVif("scan0".into()))
    );
}

#[test]
fn scan_abort_runs_on_mid_scan_cancel_and_dedicated_wlan1_ebusy_recovery() {
    let lock = Mutex::new(());

    // 1. Mid-scan cancel on scan0 invokes abort_scan("scan0") and tears down scan0.
    let cancel = AtomicBool::new(false);
    let be_cancel = ScriptedScanBackend::new(None, |_iface, _freqs, _idx, c| {
        c.store(true, Ordering::Release);
        Err("Scan cancelled".to_string())
    });
    let res_c = scan_nearby_networks_with_backend(&be_cancel, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(res_c, WifiScanOutcome::Cancelled);
    let ops_c = be_cancel.ops();
    assert!(ops_c.contains(&ScanOp::AbortScan("scan0".into())));
    assert_eq!(ops_c.last(), Some(&ScanOp::DelVif("scan0".into())));

    // 2. Dedicated wlan1 -EBUSY triggers abort_scan("wlan1") + single retry and succeeds.
    let no_cancel = AtomicBool::new(false);
    let wlan1_mode = WifiScanMode::DedicatedStaIface("wlan1".into());
    let be_w1 = ScriptedScanBackend::new(None, |_iface, _freqs, idx, _c| {
        if idx == 0 {
            Err("Wi-Fi scan busy (exit status: 240)".to_string())
        } else {
            Ok(single_bss("UsbStaNet", -55))
        }
    });
    let res_w1 = scan_nearby_networks_with_backend(&be_w1, &wlan1_mode, &[], &no_cancel, &lock);
    assert_eq!(
        res_w1,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "UsbStaNet".into(),
            rssi_dbm: -55,
            security: WifiScanSecurity::Wpa2,
        }])
    );
    assert!(be_w1.ops().contains(&ScanOp::AbortScan("wlan1".into())));

    // 3. Dedicated wlan1 timeout invokes abort_scan("wlan1") and returns Failed.
    let be_w1_to = ScriptedScanBackend::new(None, |_iface, _freqs, _idx, _c| {
        Err("Wi-Fi scan timed out".into())
    });
    let res_w1_to =
        scan_nearby_networks_with_backend(&be_w1_to, &wlan1_mode, &[], &no_cancel, &lock);
    assert_eq!(
        res_w1_to,
        WifiScanOutcome::Failed("Wi-Fi scan timed out".into())
    );
    assert!(be_w1_to.ops().contains(&ScanOp::AbortScan("wlan1".into())));
}

#[test]
fn iw_scan_abort_exit_enoent_254_recovers_timeout_and_ebusy_races() {
    assert_eq!(IW_EXIT_EBUSY, 240);
    assert_eq!(IW_EXIT_ENOENT, 254);
    assert_eq!(classify_iw_scan_abort_exit(Some(0)), Ok(()));
    assert_eq!(classify_iw_scan_abort_exit(Some(IW_EXIT_ENOENT)), Ok(()));
    assert!(classify_iw_scan_abort_exit(Some(161)).is_err());
    assert!(classify_iw_scan_abort_exit(Some(255)).is_err());
    assert!(classify_iw_scan_abort_exit(Some(1)).is_err());
    assert!(classify_iw_scan_abort_exit(None).is_err());

    let cancel = AtomicBool::new(false);
    let lock = Mutex::new(());
    let enoent_abort = classify_iw_scan_abort_exit(Some(IW_EXIT_ENOENT)).err();

    // 1. Timeout completion race: channel finished right after iw kill -> abort exits 254 (-ENOENT)
    //    -> treated as Ok(()) so sweep continues and discovers RaceRecovered on Ch 6.
    let be_to_race =
        ScriptedScanBackend::new(
            enoent_abort.clone(),
            |_iface, freqs, _idx, _c| match freqs[0] {
                2417 => Err("Wi-Fi scan timed out".to_string()),
                2437 => Ok(single_bss("RaceRecovered", -54)),
                _ => Ok(String::new()),
            },
        );
    let res_to = scan_nearby_networks_with_backend(&be_to_race, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_to,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "RaceRecovered".into(),
            rssi_dbm: -54,
            security: WifiScanSecurity::Wpa2,
        }])
    );

    // 2. Fail-closed safety when another VIF owns the active scan: abort exits 254 (-ENOENT) on
    //    scan0, next probe immediately hits -EBUSY (240) -> bails early without burning Ch 4..11.
    let be_other_vif =
        ScriptedScanBackend::new(
            enoent_abort.clone(),
            |_iface, freqs, _idx, _c| match freqs[0] {
                2412 => Ok(String::new()),
                2417 => Err("Wi-Fi scan timed out".to_string()),
                _ => Err("Wi-Fi scan busy (exit status: 240)".to_string()),
            },
        );
    let res_other =
        scan_nearby_networks_with_backend(&be_other_vif, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_other,
        WifiScanOutcome::Failed("Wi-Fi scan timed out".into())
    );
    let other_freqs: Vec<u16> = be_other_vif
        .ops()
        .iter()
        .filter_map(|op| match op {
            ScanOp::IwScan { freqs_mhz, .. } => Some(freqs_mhz[0]),
            _ => None,
        })
        .collect();
    assert_eq!(other_freqs, vec![2412, 2417, 2422]);

    // 3. Transient -EBUSY completion race on scan0 and dedicated wlan1: competing scan finishes
    //    right before abort_scan -> exits 254 (-ENOENT) -> single retry runs and succeeds.
    let seen_ch = Arc::new(AtomicBool::new(false));
    let seen_c = Arc::clone(&seen_ch);
    let be_busy_race = ScriptedScanBackend::new(enoent_abort.clone(), move |_, freqs, _, _| {
        if freqs[0] == 2437 && !seen_c.swap(true, Ordering::AcqRel) {
            Err("Wi-Fi scan busy (exit status: 240)".to_string())
        } else if freqs[0] == 2437 {
            Ok(single_bss("EbusyRaceNet", -58))
        } else {
            Ok(String::new())
        }
    });
    let res_br =
        scan_nearby_networks_with_backend(&be_busy_race, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_br,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "EbusyRaceNet".into(),
            rssi_dbm: -58,
            security: WifiScanSecurity::Wpa2,
        }])
    );

    let wlan1_mode = WifiScanMode::DedicatedStaIface("wlan1".into());
    let be_w1_race = ScriptedScanBackend::new(enoent_abort, |_iface, _freqs, idx, _c| {
        if idx == 0 {
            Err("Wi-Fi scan busy (exit status: 240)".to_string())
        } else {
            Ok(single_bss("Wlan1RaceNet", -56))
        }
    });
    let res_w1 = scan_nearby_networks_with_backend(&be_w1_race, &wlan1_mode, &[], &cancel, &lock);
    assert_eq!(
        res_w1,
        WifiScanOutcome::Ok(vec![ScannedWifiNetwork {
            ssid: "Wlan1RaceNet".into(),
            rssi_dbm: -56,
            security: WifiScanSecurity::Wpa2,
        }])
    );

    // 4. Genuine unsupported abort (-EOPNOTSUPP / exit 161) remains Err and bails immediately.
    let eopnotsupp = classify_iw_scan_abort_exit(Some(161)).err();
    let be_unsup = ScriptedScanBackend::new(eopnotsupp, |_iface, freqs, _idx, _c| {
        if freqs[0] == 2417 {
            Err("Wi-Fi scan timed out".to_string())
        } else {
            Ok(String::new())
        }
    });
    let res_unsup =
        scan_nearby_networks_with_backend(&be_unsup, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_unsup,
        WifiScanOutcome::Failed("Wi-Fi scan timed out".into())
    );
}

#[test]
fn companion_ui_explains_upload_diagnostics_and_gates_empty_saved_networks() {
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (st, _, body) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    srv.shutdown();
    assert_eq!(st, 200);
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("Scanning nearby 2.4 GHz networks..."));
    assert!(html.contains("pauses CarPlay and this Companion page"));
    assert!(html.contains("configured telemetry server"));
    assert!(html.contains("Add a Wi-Fi network in the Wi-Fi tab first"));
    assert!(html.contains("$('btn-upload').disabled=!hasNets;"));
    assert!(!html.contains('\u{2014}'));
}

#[test]
fn scan0_four_pass_union_and_strongest_rssi_deduplication() {
    assert_eq!(CONCURRENT_SCAN_PASSES, 4);
    let lock = Mutex::new(());
    let cancel = AtomicBool::new(false);

    // 4-pass union + strongest-RSSI deduplication across passes (44 single-channel iw scans).
    let be_union = ScriptedScanBackend::new(None, |_iface, freqs, call_idx, _c| {
        let pass = call_idx / CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len();
        let f = freqs[0];
        let out = match (pass, f) {
            (0, 2412) => single_bss("NetA", -68),
            (1, 2412) => concat!(
                "BSS aa:00:00:00:00:11(on scan0)\n",
                "\tcapability: ESS Privacy\n",
                "\tsignal: -51.00 dBm\n",
                "\tSSID: NetA\n",
                "\tRSN:\t * Version: 1\n",
                "\t\t * Authentication suites: SAE PSK\n",
            )
            .to_string(),
            (1, 2437) => single_bss("NetB", -54),
            (2, 2462) => single_bss("NetC", -61),
            // Pass 4 weaker NetB (-70) must NOT overwrite Pass 2's stronger -54 dBm reading.
            (3, 2437) => format!("{}{}", single_bss("NetB", -70), single_bss("NetD", -45)),
            _ => String::new(),
        };
        Ok(out)
    });
    let res_union =
        scan_nearby_networks_with_backend(&be_union, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_union,
        WifiScanOutcome::Ok(vec![
            ScannedWifiNetwork {
                ssid: "NetD".into(),
                rssi_dbm: -45,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "NetA".into(),
                rssi_dbm: -51,
                security: WifiScanSecurity::Wpa3,
            },
            ScannedWifiNetwork {
                ssid: "NetB".into(),
                rssi_dbm: -54,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "NetC".into(),
                rssi_dbm: -61,
                security: WifiScanSecurity::Wpa2,
            },
        ])
    );
    let union_scans = be_union
        .ops()
        .iter()
        .filter(|op| matches!(op, ScanOp::IwScan { .. }))
        .count();
    assert_eq!(
        union_scans,
        CONCURRENT_SCAN_PASSES * CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len()
    );
}

#[test]
fn scan0_four_pass_deadline_early_exit_cancel_and_pass1_error_surfacing() {
    let lock = Mutex::new(());
    let cancel = AtomicBool::new(false);

    // 1. Mid-pass-2 deadline expiry returns Ok with all already-discovered networks (never Failed).
    let be_deadline = ScriptedScanBackend::new(None, |_iface, freqs, call_idx, _c| {
        let pass = call_idx / CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len();
        if pass == 0 && freqs[0] == 2437 {
            return Ok(single_bss("Pass1Home", -50));
        }
        if pass == 1 && freqs[0] == 2417 {
            thread::sleep(Duration::from_millis(75));
            return Ok(single_bss("Pass2Bonus", -58));
        }
        Ok(String::new())
    });
    let res_dl = scan_nearby_networks_with_backend_timeout(
        &be_deadline,
        &scan0_mode(),
        &[],
        &cancel,
        &lock,
        Duration::from_millis(55),
    );
    assert_eq!(
        res_dl,
        WifiScanOutcome::Ok(vec![
            ScannedWifiNetwork {
                ssid: "Pass1Home".into(),
                rssi_dbm: -50,
                security: WifiScanSecurity::Wpa2,
            },
            ScannedWifiNetwork {
                ssid: "Pass2Bonus".into(),
                rssi_dbm: -58,
                security: WifiScanSecurity::Wpa2,
            },
        ])
    );
    let dl_scans = be_deadline
        .ops()
        .iter()
        .filter(|op| matches!(op, ScanOp::IwScan { .. }))
        .count();
    assert_eq!(dl_scans, CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len() + 2);
    assert_eq!(
        be_deadline.ops().last(),
        Some(&ScanOp::DelVif("scan0".into()))
    );

    // 2. Cancellation mid-pass-2 exits immediately with Cancelled and tears down scan0.
    let cancel_p2 = AtomicBool::new(false);
    let be_cancel_p2 = ScriptedScanBackend::new(None, |_iface, freqs, call_idx, c| {
        let pass = call_idx / CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len();
        if pass == 0 && freqs[0] == 2412 {
            return Ok(single_bss("Pass1Only", -52));
        }
        if pass == 1 && freqs[0] == 2422 {
            c.store(true, Ordering::Release);
        }
        Ok(String::new())
    });
    let res_c2 =
        scan_nearby_networks_with_backend(&be_cancel_p2, &scan0_mode(), &[], &cancel_p2, &lock);
    assert_eq!(res_c2, WifiScanOutcome::Cancelled);
    let c2_scans = be_cancel_p2
        .ops()
        .iter()
        .filter(|op| matches!(op, ScanOp::IwScan { .. }))
        .count();
    assert_eq!(c2_scans, CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len() + 3);
    assert_eq!(
        be_cancel_p2.ops().last(),
        Some(&ScanOp::DelVif("scan0".into()))
    );

    // 3. Pass-1-only error surfacing:
    //    3a. Clean empty Pass 1 (11/11 Ok) followed by Pass 2 errors still returns Ok([]).
    let be_p2_err = ScriptedScanBackend::new(None, |_iface, _freqs, call_idx, _c| {
        let pass = call_idx / CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len();
        if pass == 0 {
            Ok(String::new())
        } else {
            Err("Wi-Fi scan timed out".to_string())
        }
    });
    let res_p2_err =
        scan_nearby_networks_with_backend(&be_p2_err, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(res_p2_err, WifiScanOutcome::Ok(Vec::new()));

    //    3b. Pass 1 transient error with zero APs found across all passes surfaces Pass-1 error.
    let be_p1_err = ScriptedScanBackend::new(None, |_iface, freqs, call_idx, _c| {
        let pass = call_idx / CONCURRENT_24GHZ_SCAN_FREQS_MHZ.len();
        if pass == 0 && freqs[0] == 2417 {
            Err("transient pass1 EIO".to_string())
        } else {
            Ok(String::new())
        }
    });
    let res_p1_err =
        scan_nearby_networks_with_backend(&be_p1_err, &scan0_mode(), &[], &cancel, &lock);
    assert_eq!(
        res_p1_err,
        WifiScanOutcome::Failed("transient pass1 EIO".into())
    );
}
