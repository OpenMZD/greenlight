// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit and HTTP integration tests for dedicated non-AP STA (`wlan1`) Wi-Fi scanning,
//! `iw scan` RSSI/security/AP-exclusion parsing, `iw scan abort` / `-EBUSY` / `-ENOENT` recovery,
//! and concurrent `/api/wifi/scan` serialization.

mod common;

use flate2::read::GzDecoder;
use greenlight_sync::{
    CompanionStatusSnapshot, DEDICATED_SCAN_TIMEOUT, IW_EXIT_EBUSY, IW_EXIT_ENOENT,
    ScannedWifiNetwork, SetupServerConfig, SetupServerHandle, WifiScanBackend, WifiScanMode,
    WifiScanOutcome, WifiScanSecurity, build_iw_scan_abort_args, build_iw_scan_args,
    classify_iw_scan_abort_exit, parse_iw_scan_networks_excluding, parse_iw_scan_ssids,
    scan_nearby_networks_with_backend,
};
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanOp {
    AbortScan(String),
    IwScan {
        iface: String,
        freqs_mhz: Vec<u16>,
        flush: bool,
    },
}

#[derive(Default)]
struct MockScanBackend {
    ops: Mutex<Vec<ScanOp>>,
    scan_output: String,
    hold_scan_until: Option<Arc<AtomicBool>>,
    scan_entered: Option<Arc<AtomicBool>>,
}

impl MockScanBackend {
    fn ops(&self) -> Vec<ScanOp> {
        self.ops.lock().unwrap().clone()
    }
}

impl WifiScanBackend for MockScanBackend {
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
        Ok(self.scan_output.clone())
    }
}

const SAMPLE_IW_SCAN: &str = "\
BSS aa:bb:cc:dd:ee:01(on wlan1)
\tfreq: 2437
\tcapability: ESS Privacy ShortSlotTime (0x0431)
\tsignal: -44.00 dBm
\tSSID: HomeFiber
\tRSN:\t * Version: 1
\t\t * Group cipher: CCMP
\t\t * Pairwise ciphers: CCMP
\t\t * Authentication suites: SAE PSK
BSS aa:bb:cc:dd:ee:02(on wlan1)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -49.00 dBm
\tSSID: \\xf0\\x9f\\x8d\\x82
BSS aa:bb:cc:dd:ee:03(on wlan1)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -58.00 dBm
\tSSID: Corp-8021X
\tRSN:\t * Version: 1
\t\t * Authentication suites: IEEE 802.1X
BSS aa:bb:cc:dd:ee:04(on wlan1)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -63.00 dBm
\tSSID: GarageNet
\tRSN:\t * Version: 1
\t\t * Authentication suites: PSK
BSS aa:bb:cc:dd:ee:05(on wlan1)
\tfreq: 2437
\tcapability: ESS Privacy (0x0011)
\tsignal: -81.00 dBm
\tSSID: GarageNet
\tRSN:\t * Version: 1
\t\t * Authentication suites: PSK
BSS aa:bb:cc:dd:ee:06(on wlan1)
\tfreq: 2462
\tcapability: ESS ShortSlotTime (0x0401)
\tsignal: -70.00 dBm
\tSSID: CoffeeGuest
BSS aa:bb:cc:dd:ee:07(on wlan1)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -30.00 dBm
\tSSID: MZD-AP
BSS aa:bb:cc:dd:ee:08(on wlan1)
\tfreq: 2462
\tcapability: ESS Privacy (0x0011)
\tsignal: -31.00 dBm
\tSSID: Mazda3-Live-AP
BSS aa:bb:cc:dd:ee:09(on wlan1)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -40.00 dBm
\tSSID: 
BSS aa:bb:cc:dd:ee:0a(on wlan1)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -41.00 dBm
\tSSID: \\x00\\x00\\x00\\x00
BSS aa:bb:cc:dd:ee:0b(on wlan1)
\tfreq: 2412
\tcapability: ESS Privacy (0x0011)
\tsignal: -42.00 dBm
\tSSID:    
";

fn raw_http_bytes(addr: SocketAddr, req: &[u8]) -> (u16, String, Vec<u8>) {
    common::raw_http_exchange_bytes(addr, req, Duration::from_secs(3), false)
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
    // Realistic UniFi/Cisco/Eero `iw dev wlan1 scan` output with IE 11 (`\tBSS Load:`) and
    // IE 90 (`\tBSS Max Idle Period:`) between `\tSSID:` and `\tRSN:`, RFC 8110 OWE Enhanced Open,
    // non-finite/out-of-range RSSI strings, and intentional leading/trailing spaces in SSIDs.
    let raw = concat!(
        "BSS 10:20:30:40:50:01(on wlan1)\r\n",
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
        "BSS 10:20:30:40:50:02(on wlan1)\n",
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
        "BSS 10:20:30:40:50:03(on wlan1)\n",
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
        "BSS 10:20:30:40:50:04(on wlan1)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -60.00 dBm\n",
        "\tSSID:  LeadingSpace\r\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:05(on wlan1)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -61.00 dBm\n",
        "\tSSID: TrailingSpace \r\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:06(on wlan1)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: NaN dBm\n",
        "\tSSID: NanRssiNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:07(on wlan1)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: inf dBm\n",
        "\tSSID: InfRssiNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:08(on wlan1)\n",
        "\tcapability: ESS Privacy (0x0011)\n",
        "\tsignal: -150.0 dBm\n",
        "\tSSID: WeakClampedNet\n",
        "\tRSN:\t * Version: 1\n",
        "\t\t * Authentication suites: PSK\n",
        "BSS 10:20:30:40:50:09(on wlan1)\n",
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
fn companion_http_dedicated_wlan1_serializes_concurrent_scans_and_serves_polished_ui() {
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
                wifi_scan_mode: Some(WifiScanMode::DedicatedStaIface("wlan1".to_string())),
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
    assert!(ui_html.contains("id=\"btn-refresh\""));
    assert!(ui_html.contains("id=\"nearby-group\""));
    assert!(ui_html.contains("rssiToBars"));
    assert!(ui_html.contains("wifiSvg"));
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
    assert_eq!(
        backend.ops(),
        vec![ScanOp::IwScan {
            iface: "wlan1".into(),
            freqs_mhz: vec![],
            flush: false,
        }]
    );
    srv.shutdown();
}

#[test]
fn dedicated_scan_timeout_chain_agrees_across_server_and_ui() {
    assert_eq!(DEDICATED_SCAN_TIMEOUT, Duration::from_secs(10));
    assert_eq!(
        build_iw_scan_args("wlan1", &[], false),
        vec!["dev", "wlan1", "scan"]
    );
    assert_eq!(
        build_iw_scan_abort_args("wlan1"),
        vec!["dev", "wlan1", "scan", "abort"]
    );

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
        .split("const SCAN_TIMEOUT_MS")
        .nth(1)
        .and_then(|rest| rest.trim_start().strip_prefix('='))
        .and_then(|rest| rest.split(';').next())
        .and_then(|num| num.trim().parse().ok())
        .expect("companion UI must declare numeric SCAN_TIMEOUT_MS");
    assert!(
        Duration::from_millis(js_timeout_ms) >= DEDICATED_SCAN_TIMEOUT + Duration::from_secs(5),
        "JS client scan timeout ({js_timeout_ms} ms) must exceed DEDICATED_SCAN_TIMEOUT ({DEDICATED_SCAN_TIMEOUT:?})"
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
        let idx = {
            let mut n = self.scan_calls.lock().unwrap();
            let cur = *n;
            *n += 1;
            cur
        };
        (self.on_scan)(iface, freqs_mhz, idx, cancel)
    }
}

fn single_bss(ssid: &str, signal_dbm: i32) -> String {
    format!(
        "BSS aa:00:00:00:00:01(on wlan1)\n\tcapability: ESS Privacy\n\tsignal: {signal_dbm}.00 dBm\n\tSSID: {ssid}\n\tRSN:\t * Version: 1\n\t\t * Authentication suites: PSK\n"
    )
}

#[test]
fn scan_abort_runs_on_mid_scan_cancel_timeout_and_dedicated_wlan1_ebusy_recovery() {
    let lock = Mutex::new(());
    let wlan1_mode = WifiScanMode::DedicatedStaIface("wlan1".into());

    // 1. Mid-scan cancel on wlan1 invokes abort_scan("wlan1") and returns Cancelled.
    let cancel = AtomicBool::new(false);
    let be_cancel = ScriptedScanBackend::new(None, |_iface, _freqs, _idx, c| {
        c.store(true, Ordering::Release);
        Err("Scan cancelled".to_string())
    });
    let res_c = scan_nearby_networks_with_backend(&be_cancel, &wlan1_mode, &[], &cancel, &lock);
    assert_eq!(res_c, WifiScanOutcome::Cancelled);
    assert!(be_cancel.ops().contains(&ScanOp::AbortScan("wlan1".into())));

    // 2. Dedicated wlan1 -EBUSY triggers abort_scan("wlan1") + single retry and succeeds.
    let no_cancel = AtomicBool::new(false);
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
fn iw_scan_abort_exit_enoent_254_recovers_dedicated_wlan1_ebusy_race() {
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
    let wlan1_mode = WifiScanMode::DedicatedStaIface("wlan1".into());
    let enoent_abort = classify_iw_scan_abort_exit(Some(IW_EXIT_ENOENT)).err();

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

    // Genuine unsupported abort (-EOPNOTSUPP / exit 161) fails closed without retrying.
    let eopnotsupp = classify_iw_scan_abort_exit(Some(161)).err();
    let be_unsup = ScriptedScanBackend::new(eopnotsupp, |_iface, _freqs, _idx, _c| {
        Err("Wi-Fi scan busy (exit status: 240)".to_string())
    });
    let res_unsup = scan_nearby_networks_with_backend(&be_unsup, &wlan1_mode, &[], &cancel, &lock);
    assert_eq!(
        res_unsup,
        WifiScanOutcome::Failed("Wi-Fi scan busy (exit status: 240)".into())
    );
}

#[test]
fn companion_ui_supports_phone_lte_diag_relay_without_saved_wifi() {
    let srv = SetupServerHandle::start(
        SetupServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ..SetupServerConfig::default()
        },
        None,
    )
    .unwrap();
    let addr = srv.bind_addr();
    let (st, head, body) = raw_http_bytes(
        addr,
        format!("GET / HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes(),
    );
    srv.shutdown();
    assert_eq!(st, 200);
    assert!(head.contains("connect-src 'self' https://telemetry.greenlight.harding.dev"));
    let html = String::from_utf8(body).unwrap();
    for required in [
        "Home Wi-Fi",
        "Nearby Networks",
        "Add Network Manually",
        "Scanning nearby 2.4 GHz networks...",
        "Send Diagnostics",
        "Save Flight Log (.tar.gz)",
        "without interrupting CarPlay",
        "Fetching from car...",
        "Uploading...",
        "'Sent'",
        "/api/logs/relay-meta",
        "/api/logs/latest",
        "/api/logs/relay-complete",
        "X-Greenlight-Device-Id",
        "X-Greenlight-Version",
        "xhr.withCredentials = false;",
        "$('btn-upload').disabled = !S || uploadBusy || updateBusy || updateRebooting;",
        "Not used for default",
        "Optional (old token cleared)",
        "Turn off to pause a network without deleting it.",
        "let reloading = false;",
        "id=\"nearby-err\"",
        "Included in .p12",
        "preventScroll: true",
        "ta.style.fontSize = '17px';",
        "Object.assign({}, opts, { headers: h })",
        "prefers-color-scheme: dark",
    ] {
        assert!(
            html.contains(required),
            "Companion HTML missing {required:?}"
        );
    }
    for forbidden in [
        "/api/upload-now",
        "X-Greenlight-Filename",
        "briefly pauses CarPlay Wi-Fi",
        "Turn off for phone hotspots so your car only uses it when you ask.",
        "role=\"tablist\"",
        "Vehicle Profile",
        "\u{2014}",
    ] {
        assert!(
            !html.contains(forbidden),
            "Companion HTML contains forbidden {forbidden:?}"
        );
    }
}
