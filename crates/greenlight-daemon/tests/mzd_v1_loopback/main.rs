// SPDX-License-Identifier: GPL-3.0-or-later
//! Fast (`< 5 s`) Fork A / B / C loopback integration suite for `greenlightd` against `mzd-kit` v1
//! (`mzd-protocol 0.4.6` + `mzd-vm`) and `cprxd` `IPC_V1`:
//!
//! 1. `fork_abc_in_process_loopback`: always runs (macOS, Linux, isolated CI/Docker) against an
//!    in-process mock `mzdd` (`/run/mzd/*`) + mock `cprxd` (`/run/cprxd/{control,hid}.sock`).
//! 2. `fork_c_live_mzd_vm_loopback`: spawns `mzd-vm` and verifies live `CmdGuestReady`,
//!    `EvtVolumeUi`, `CmdSetNightTrimStep`, `CmdSetRadioCoex`, and Reverse engage/disengage.
//! 3. `mzd_vm_live_greenlightd_renders_kodo_via_mzd_display`: runs `greenlightd --cmu --exit-on-shutdown`
//!    inside `mzd-vm` and verifies live Kodo GL rendering through `mzd-display::GlDisplay`.
//! 4. `mzd_vm_live_greenlightd_reverse_camera_shm_and_acc_off_on_wake`: verifies `GUEST_CAP_REVERSE_RENDER`,
//!    live Kodo Reverse compositing from `camera.shm`, `NoSignal` clearing, and ACC Off -> On wake.
//! 5. `mzd_vm_live_greenlightd_usb_os_bundle_modal_insert_motion_reverse_and_remove`: verifies
//!    `GUEST_CAP_BOOT_UI`, native USB OS modal motion/Reverse/remove guards, and Try/Install actions.
//! 6. `mzd_vm_live_greenlightd_post_usb_dismiss_multi_detent_home_and_settings_scroll`: verifies
//!    post-modal multi-detent clamping and `EnterBootMenu` roundtrip.
//! 7. `mzd_vm_cprxd_sim_greenlightd_three_process_e2e_loopback`: full live 3-process E2E across
//!    `mzd-vm`, `cprxd --sim`, and `greenlightd`.

mod fork_abc;
mod fork_c_vm;
mod harness;
mod three_proc;
mod usb_modal;

#[test]
fn fork_abc_in_process_loopback() {
    fork_abc::run();
}

#[test]
fn fork_c_live_mzd_vm_loopback() {
    fork_c_vm::run_live_mzd_vm_loopback();
}

#[test]
fn mzd_vm_live_greenlightd_renders_kodo_via_mzd_display() {
    fork_c_vm::run_renders_kodo_via_mzd_display();
}

#[test]
fn mzd_vm_live_greenlightd_reverse_camera_shm_and_acc_off_on_wake() {
    fork_c_vm::run_reverse_camera_shm_and_acc_off_on_wake();
}

#[test]
fn mzd_vm_live_greenlightd_usb_os_bundle_modal_insert_motion_reverse_and_remove() {
    usb_modal::run_usb_os_bundle_modal_lifecycle();
}

#[test]
fn mzd_vm_live_greenlightd_post_usb_dismiss_multi_detent_home_and_settings_scroll() {
    usb_modal::run_post_usb_dismiss_multi_detent_home_and_settings_scroll();
}

#[test]
fn mzd_vm_cprxd_sim_greenlightd_three_process_e2e_loopback() {
    three_proc::run();
}
