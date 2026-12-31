// SPDX-License-Identifier: GPL-3.0-or-later
//! `mzd-kit.lock` SSOT parsing, semver validation, Docker builder image hashing, and `lock-env`.

use crate::DynResult;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

#[derive(Deserialize)]
pub struct KitLock {
    pub schema: u32,
    pub kit_version: String,
    pub profile: String,
    pub base_bundle: String,
    pub base_sha256: String,
    #[serde(default)]
    pub layers: Vec<KitLayer>,
}

#[derive(Deserialize)]
pub struct KitLayer {
    pub id: String,
    pub bundle: String,
    pub sha256: String,
}

pub fn load_lock(path: &Path) -> DynResult<KitLock> {
    let lock: KitLock = toml::from_str(&fs::read_to_string(path)?)?;
    if lock.schema != 1 {
        return Err(format!("unsupported mzd-kit.lock schema {}", lock.schema).into());
    }
    Ok(lock)
}

pub fn find_cprxd_layer(lock: &KitLock) -> DynResult<&KitLayer> {
    lock.layers
        .iter()
        .find(|l| l.id == "cprxd")
        .ok_or_else(|| "mzd-kit.lock missing cprxd layer".into())
}

pub fn cprxd_version(layer: &KitLayer) -> DynResult<&str> {
    layer
        .bundle
        .strip_prefix("cprxd-layer-")
        .and_then(|s| s.strip_suffix(".tar.zst"))
        .ok_or_else(|| "cannot derive cprxd version from mzd-kit.lock".into())
}

pub fn validate_semver(ver: &str, label: &str) -> DynResult<()> {
    let (core, pre) = match ver.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (ver, None),
    };
    let core_ok = core.split('.').count() == 3
        && core
            .split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let pre_ok = pre.is_none_or(|p| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    });
    if !core_ok || !pre_ok {
        return Err(format!("invalid {label} '{ver}' (expected X.Y.Z[-prerelease])").into());
    }
    Ok(())
}

/// Hash `scripts/Dockerfile.armhf` together with `kit_version` so bumping `mzd-kit.lock`
/// automatically invalidates and rebuilds the pinned ARMv7 Docker builder image.
pub fn armhf_image_sha12(root: &Path, kit_version: &str) -> DynResult<String> {
    let mut h = Sha256::new();
    h.update(fs::read(root.join("scripts/Dockerfile.armhf"))?);
    h.update(b"\nMZD_TOOLS_VERSION=");
    h.update(kit_version.as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex[..12].to_owned())
}

/// Render `KEY=VALUE` pins from `mzd-kit.lock` for CI and release workflows (`cargo xtask lock-env`).
pub fn format_lock_env(root: &Path) -> DynResult<String> {
    let lock = load_lock(&root.join("mzd-kit.lock"))?;
    validate_semver(&lock.kit_version, "mzd-kit.lock kit_version")?;
    let cprxd_ver = cprxd_version(find_cprxd_layer(&lock)?)?;
    validate_semver(cprxd_ver, "mzd-kit.lock cprxd bundle version")?;
    let sha12 = armhf_image_sha12(root, &lock.kit_version)?;
    Ok(format!(
        "MZD_TOOLS_VERSION={}\nCPRXD_SIM_VERSION={cprxd_ver}\nGREENLIGHT_ARMHF_IMAGE_SHA12={sha12}\n",
        lock.kit_version
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo_root;

    #[test]
    fn lock_env_derives_versions_and_kit_version_sensitive_image_sha() {
        let root = repo_root().expect("repo root");
        let env_out = format_lock_env(&root).expect("lock-env");
        assert!(env_out.contains("MZD_TOOLS_VERSION="));
        assert!(env_out.contains("CPRXD_SIM_VERSION="));
        assert!(env_out.contains("GREENLIGHT_ARMHF_IMAGE_SHA12="));
        let h1 = armhf_image_sha12(&root, "0.4.8").expect("sha1");
        let h2 = armhf_image_sha12(&root, "0.4.9").expect("sha2");
        assert_eq!(h1.len(), 12);
        assert_ne!(h1, h2);
    }
}
