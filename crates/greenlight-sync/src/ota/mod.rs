// SPDX-License-Identifier: GPL-3.0-or-later
//! Atomic single-file `.mzd` update staging onto `p4:/mzd-boot/persist/mzd/staged-update.mzd`
//! (delegating authoritative `manifest.toml` schema v2 and SHA-256 verification to Layer-1
//! `mzdd` -> `/bin/mzd-boot verify-bundle`) and Stage 2 `last-boot-error.txt` helpers.

mod staged_update;

pub use staged_update::{
    DEFAULT_MZD_PERSIST_DIR, ESTIMATED_UNCOMPRESSED_OS_RATIO, LAST_BOOT_ERROR_FILENAME,
    MAX_LAST_BOOT_ERROR_BYTES, MAX_STAGED_UPDATE_MZD_BYTES, MZD_ZIP_MAGIC, OtaError,
    STAGED_UPDATE_FILENAME, STAGED_UPDATE_SPACE_MARGIN_BYTES, STAGED_UPDATE_TMP_PREFIX,
    StagedBundleReceipt, clear_last_boot_error, read_last_boot_error,
    required_p4_free_bytes_for_mzd, stage_mzd_update_to_p4, stage_mzd_update_to_p4_with_options,
};
pub(crate) use staged_update::{
    check_staged_update_free_space, commit_staged_mzd_temp_file, create_staged_mzd_temp_file,
    reclaim_stale_staged_updates, remove_staged_update_file,
};
