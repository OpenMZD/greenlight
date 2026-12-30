// SPDX-License-Identifier: GPL-3.0-or-later
//! Pure-Rust POSIX ustar + gzip (`.tar.gz`) archive writer using `flate2` (`rust_backend`),
//! enforcing a strict compressed output ceiling (`<= 2 MiB` default) without corrupting trailers.

use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::{self, Write};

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
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    for entry in entries {
        write_ustar_entry(&mut gz, &entry.path, &entry.bytes, entry.mtime_secs)?;
    }
    // Standard POSIX tar EOF marker: two 512-byte zero blocks.
    gz.write_all(&[0u8; 1024])?;
    gz.finish()
}

fn write_ustar_entry<W: Write>(
    writer: &mut W,
    raw_path: &str,
    data: &[u8],
    mtime_secs: u64,
) -> io::Result<()> {
    let clean_path = sanitize_archive_path(raw_path)?;
    let (prefix, name) = split_ustar_path(&clean_path)?;

    let mut hdr = [0u8; 512];
    hdr[0..name.len()].copy_from_slice(name.as_bytes());
    write_octal(&mut hdr[100..108], 0o644);
    write_octal(&mut hdr[108..116], 0);
    write_octal(&mut hdr[116..124], 0);
    write_octal(&mut hdr[124..136], data.len() as u64);
    write_octal(&mut hdr[136..148], mtime_secs);
    hdr[148..156].fill(b' ');
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[265..269].copy_from_slice(b"root");
    hdr[297..301].copy_from_slice(b"root");
    if !prefix.is_empty() {
        hdr[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    }

    let checksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let cksum_str = format!("{checksum:06o}\0 ");
    hdr[148..156].copy_from_slice(cksum_str.as_bytes());

    writer.write_all(&hdr)?;
    writer.write_all(data)?;

    let rem = data.len() % 512;
    if rem != 0 {
        let pad = [0u8; 512];
        writer.write_all(&pad[..512 - rem])?;
    }
    Ok(())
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

fn split_ustar_path(path: &str) -> io::Result<(&str, &str)> {
    if path.len() <= 100 {
        return Ok(("", path));
    }
    if path.len() > 255 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("tar entry path exceeds 255 bytes: {path:?}"),
        ));
    }
    for (idx, b) in path.bytes().enumerate() {
        if b == b'/' {
            let prefix = &path[..idx];
            let name = &path[idx + 1..];
            if !prefix.is_empty() && prefix.len() <= 155 && !name.is_empty() && name.len() <= 100 {
                return Ok((prefix, name));
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("cannot split tar entry path into ustar prefix/name: {path:?}"),
    ))
}

fn write_octal(field: &mut [u8], value: u64) {
    let digits = field.len().saturating_sub(1);
    let mut v = value;
    for slot in field[..digits].iter_mut().rev() {
        *slot = b'0' + (v & 7) as u8;
        v >>= 3;
    }
    field[digits] = 0;
}
