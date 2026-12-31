// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded `.tar.gz` archive writer using the standard `tar` and `flate2` crates,
//! enforcing a strict compressed output ceiling (`<= 2 MiB` default) without corrupting trailers.

use flate2::Compression;
use flate2::write::GzEncoder;
use std::io;
use tar::{Builder, EntryType, Header};

/// Default compressed `.tar.gz` bundle cap (2 MiB).
pub const DEFAULT_MAX_BUNDLE_COMPRESSED_BYTES: usize = 2 * 1024 * 1024;

/// A single prioritized archive entry buffered in RAM before gzip encoding.
#[derive(Debug, Clone)]
pub struct ArchiveEntry {
    pub path: String,
    pub bytes: Vec<u8>,
    pub mtime_secs: u64,
    /// Lower numeric value = higher retention priority if compressed cap is hit.
    pub priority: u8,
}

/// Encode `entries` into a valid POSIX ustar `.tar.gz` strictly `<= max_compressed_bytes`.
///
/// If the initial full archive exceeds `max_compressed_bytes`, drops lowest-priority entries
/// first (never corrupting the tar or gzip stream) and returns `(gz_bytes, included_paths)`.
pub fn build_bounded_tar_gz(
    mut entries: Vec<ArchiveEntry>,
    max_compressed_bytes: usize,
) -> io::Result<(Vec<u8>, Vec<String>)> {
    if max_compressed_bytes < 512 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "max_compressed_bytes must be at least 512",
        ));
    }

    // Sort by (priority, path) so critical entries stay near the front if trimming is needed.
    entries.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| a.path.cmp(&b.path))
    });

    let full = encode_ustar_gz(&entries)?;
    if full.len() <= max_compressed_bytes {
        let names = entries.into_iter().map(|e| e.path).collect();
        return Ok((full, names));
    }

    // Drop lowest-priority entries from the tail until the compressed output fits cleanly.
    while !entries.is_empty() {
        entries.pop();
        let candidate = encode_ustar_gz(&entries)?;
        if candidate.len() <= max_compressed_bytes {
            let names = entries.into_iter().map(|e| e.path).collect();
            return Ok((candidate, names));
        }
    }

    let empty = encode_ustar_gz(&[])?;
    if empty.len() <= max_compressed_bytes {
        Ok((empty, Vec::new()))
    } else {
        Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "archive exceeds max_compressed_bytes even when empty",
        ))
    }
}

/// Encode `entries` into a deterministic POSIX ustar `.tar.gz` byte vector.
pub fn encode_ustar_gz(entries: &[ArchiveEntry]) -> io::Result<Vec<u8>> {
    let gz = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = Builder::new(gz);
    for entry in entries {
        let clean_path = sanitize_archive_path(&entry.path)?;
        let mut header = Header::new_ustar();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(entry.mtime_secs);
        header.set_size(entry.bytes.len() as u64);
        header.set_username("root")?;
        header.set_groupname("root")?;
        builder.append_data(&mut header, &clean_path, entry.bytes.as_slice())?;
    }
    let gz = builder.into_inner()?;
    gz.finish()
}

fn sanitize_archive_path(raw: &str) -> io::Result<String> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe tar entry path {raw:?}"),
        ));
    }
    Ok(trimmed.to_string())
}
