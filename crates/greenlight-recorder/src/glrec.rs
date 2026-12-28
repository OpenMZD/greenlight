//! Power-loss-safe CRC32-framed `.glrec` event block writer and reader.

use crate::events::FlightRecord;
use std::io::{self, Read, Write};

pub const GLREC_BLOCK_MAGIC: [u8; 4] = *b"GLR1";

/// Standard IEEE 802.3 CRC32 (table-free, zero dependencies).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Power-loss-safe CRC32-framed `.glrec` block writer.
pub struct GlrecWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
    block_bytes: usize,
}

impl<W: Write> GlrecWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            pending: Vec::with_capacity(16 * 1024),
            block_bytes: 16 * 1024,
        }
    }

    pub fn push_raw_line(&mut self, json_line: &[u8]) -> io::Result<()> {
        self.pending.extend_from_slice(json_line);
        if !json_line.ends_with(b"\n") {
            self.pending.push(b'\n');
        }
        if self.pending.len() >= self.block_bytes {
            self.flush_block()?;
        }
        Ok(())
    }

    pub fn push_record(&mut self, rec: &FlightRecord) -> io::Result<()> {
        serde_json::to_writer(&mut self.pending, rec)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.pending.push(b'\n');
        if self.pending.len() >= self.block_bytes {
            self.flush_block()?;
        }
        Ok(())
    }

    pub fn flush_block(&mut self) -> io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let len = self.pending.len() as u32;
        let crc = crc32_ieee(&self.pending);
        self.inner.write_all(&GLREC_BLOCK_MAGIC)?;
        self.inner.write_all(&len.to_le_bytes())?;
        self.inner.write_all(&crc.to_le_bytes())?;
        self.inner.write_all(&self.pending)?;
        self.inner.flush()?;
        self.pending.clear();
        Ok(())
    }

    pub fn into_inner(mut self) -> io::Result<W> {
        self.flush_block()?;
        Ok(self.inner)
    }

    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }
}

/// Read all intact records from a `.glrec` file, stopping cleanly at any truncated or corrupt tail
/// block caused by an abrupt power cut (IGN-OFF).
pub fn read_glrec<R: Read>(mut reader: R) -> (Vec<FlightRecord>, usize) {
    let mut records = Vec::new();
    let mut skipped_tail_blocks = 0usize;
    let mut hdr = [0u8; 12];
    loop {
        match reader.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(_) => {
                skipped_tail_blocks += 1;
                break;
            }
        }
        if hdr[0..4] != GLREC_BLOCK_MAGIC {
            skipped_tail_blocks += 1;
            break;
        }
        let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        let want_crc = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        if len == 0 || len > 4 * 1024 * 1024 {
            skipped_tail_blocks += 1;
            break;
        }
        let mut payload = vec![0u8; len];
        if reader.read_exact(&mut payload).is_err() {
            skipped_tail_blocks += 1;
            break;
        }
        if crc32_ieee(&payload) != want_crc {
            skipped_tail_blocks += 1;
            break;
        }
        for line in payload.split(|&b| b == b'\n') {
            if line.is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_slice::<FlightRecord>(line) {
                records.push(rec);
            }
        }
    }
    (records, skipped_tail_blocks)
}
