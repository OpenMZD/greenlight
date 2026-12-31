// SPDX-License-Identifier: GPL-3.0-or-later
//! Streaming FIPS 180-4 SHA-256 and SHA-512 hashers backed by the standard `sha2` crate.

use super::Sha256Digest;
use sha2::Digest;
use std::io::{self, Read};

const STREAM_BUF_LEN: usize = 64 * 1024;

#[derive(Clone, Default)]
pub struct Sha256(sha2::Sha256);

impl Sha256 {
    pub fn new() -> Self {
        Self(sha2::Sha256::new())
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> Sha256Digest {
        Sha256Digest(self.0.finalize().into())
    }

    pub fn hash_bytes(data: &[u8]) -> Sha256Digest {
        Sha256Digest(sha2::Sha256::digest(data).into())
    }

    pub fn hash_reader<R: Read>(reader: &mut R) -> io::Result<(Sha256Digest, u64)> {
        let mut h = Self::new();
        let mut buf = vec![0u8; STREAM_BUF_LEN];
        let mut total = 0u64;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
            total = total.saturating_add(n as u64);
        }
        Ok((h.finalize(), total))
    }
}

#[derive(Clone, Default)]
pub struct Sha512(sha2::Sha512);

impl Sha512 {
    pub fn new() -> Self {
        Self(sha2::Sha512::new())
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> [u8; 64] {
        self.0.finalize().into()
    }

    pub fn hash_bytes(data: &[u8]) -> [u8; 64] {
        sha2::Sha512::digest(data).into()
    }
}
