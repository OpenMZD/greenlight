// SPDX-License-Identifier: GPL-3.0-or-later
//! Strictly read-only shared-memory reader for Layer-1 `/run/mzd/camera.shm`.
//!
//! Opens the `mzd-cam`-owned SHM file strictly `O_RDONLY | O_NOFOLLOW | O_CLOEXEC` (`PROT_READ`),
//! providing tear-free Acquire-fenced access to 2-slot ping-pong RGB565 backup camera frames
//! (`reserved[4] == 1`) and legacy single-slot BGRA8888 frames (`reserved[4] == 0`).

pub const CAMERA_SHM_MAGIC: u32 = 0x474C_5052; // "GLPR"
pub const CAMERA_SHM_HEADER_BYTES: usize = 64;
pub const CAMERA_MAX_W: usize = 800;
pub const CAMERA_MAX_H: usize = 480;
pub const CAMERA_LEGACY_FRAME_BYTES: usize = CAMERA_MAX_W * CAMERA_MAX_H * 4;
pub const CAMERA_LEGACY_SHM_TOTAL_BYTES: usize =
    CAMERA_SHM_HEADER_BYTES + CAMERA_LEGACY_FRAME_BYTES;

/// Lock-free 2-slot ping-pong RGB565 SHM layout constants shared bit-for-bit with `mzd-cam`.
pub const SHM_PING_PONG_SLOT0_OFFSET: usize = 4096;
pub const SHM_RGB565_DEFAULT_SLOT_STRIDE: usize = 692_224; // 0x000A_9000 (page-aligned >= 720*480*2)
pub const SHM_RGB565_MIN_TOTAL_BYTES: usize =
    SHM_PING_PONG_SLOT0_OFFSET + 2 * SHM_RGB565_DEFAULT_SLOT_STRIDE; // 1_388_544

/// SHM pixel payload format carried in [`CameraShmHeader::reserved`]`[4]` (byte offset 44, `u32`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmPixelFormat {
    /// Legacy single-slot 800x480 BGRA8888 at byte offset 64 (`reserved[4] == 0`).
    LegacyBgra8888 = 0,
    /// Lock-free 2-slot ping-pong RGB565 (`GL_RGB` / `GL_UNSIGNED_SHORT_5_6_5`, LE `u16`, `reserved[4] == 1`).
    PingPongRgb565 = 1,
}

impl ShmPixelFormat {
    #[inline]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::LegacyBgra8888),
            1 => Some(Self::PingPongRgb565),
            _ => None,
        }
    }
}

/// Validated byte slice coordinates for the active 2-slot ping-pong RGB565 frame in SHM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb565SlotLayout {
    pub seq: u32,
    pub slot: usize,
    pub width: u32,
    pub height: u32,
    pub byte_offset: usize,
    pub byte_len: usize,
}

/// 64-byte C-ABI header at byte offset 0 of `/run/mzd/camera.shm`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CameraShmHeader {
    pub magic: u32,
    pub active: u32,
    pub frame_seq: u32,
    pub width: u32,
    pub height: u32,
    pub fps_x10: u32,
    pub provider_kind: u32,
    pub reserved: [u32; 9],
}

impl CameraShmHeader {
    /// Read SHM pixel format from `reserved[4]` (byte offset 44).
    #[inline]
    pub const fn pixel_format(&self) -> Option<ShmPixelFormat> {
        ShmPixelFormat::from_raw(self.reserved[4])
    }

    /// Validate and compute byte range of the active 2-slot ping-pong RGB565 slot (`reserved[4] == 1`).
    #[inline]
    pub const fn rgb565_slot_layout(&self, mapped_len: usize) -> Option<Rgb565SlotLayout> {
        if self.magic != CAMERA_SHM_MAGIC || self.active != 1 || self.frame_seq == 0 {
            return None;
        }
        if self.reserved[4] != ShmPixelFormat::PingPongRgb565 as u32 {
            return None;
        }
        if self.width == 0
            || self.height == 0
            || self.width > CAMERA_MAX_W as u32
            || self.height > CAMERA_MAX_H as u32
        {
            return None;
        }
        let Some(pixels) = (self.width as usize).checked_mul(self.height as usize) else {
            return None;
        };
        let Some(byte_len) = pixels.checked_mul(2) else {
            return None;
        };
        let slot_stride = self.reserved[5] as usize;
        if slot_stride < byte_len {
            return None;
        }
        let slot = (self.reserved[3] & 1) as usize;
        let Some(slot_off) = slot.checked_mul(slot_stride) else {
            return None;
        };
        let Some(byte_offset) = SHM_PING_PONG_SLOT0_OFFSET.checked_add(slot_off) else {
            return None;
        };
        let Some(end) = byte_offset.checked_add(byte_len) else {
            return None;
        };
        if end > mapped_len {
            return None;
        }
        Some(Rgb565SlotLayout {
            seq: self.frame_seq,
            slot,
            width: self.width,
            height: self.height,
            byte_offset,
            byte_len,
        })
    }
}

#[cfg(unix)]
mod unix_reader {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::Path;
    use std::sync::atomic::{Ordering, fence};

    /// Strictly read-only mmap reader for `/run/mzd/camera.shm`.
    pub struct CameraShmReader {
        ptr: *const u8,
        len: usize,
    }

    // SAFETY: Mapping is strictly read-only (`PROT_READ`); all reads are volatile + Acquire-fenced.
    unsafe impl Send for CameraShmReader {}

    impl CameraShmReader {
        /// Open an existing Layer-1-owned SHM file strictly read-only (`O_RDONLY | O_NOFOLLOW`,
        /// `PROT_READ`). Never creates, resizes, or writes to the file.
        pub fn open_readonly(path: &Path) -> std::io::Result<Self> {
            let f = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)?;
            let meta = f.metadata()?;
            if !meta.file_type().is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "SHM path must be a regular file",
                ));
            }
            let file_len = meta.len() as usize;
            if file_len < SHM_RGB565_MIN_TOTAL_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "SHM file smaller than RGB565 ping-pong ring",
                ));
            }
            // SAFETY: `f` is an open regular file of length `file_len >= SHM_RGB565_MIN_TOTAL_BYTES`;
            // mapped read-only and unmapped once in `Drop`.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    file_len,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    f.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self {
                ptr: ptr as *const u8,
                len: file_len,
            })
        }

        #[inline]
        fn read_seq_acquire(&self) -> u32 {
            // SAFETY: `self.len >= SHM_RGB565_MIN_TOTAL_BYTES > CAMERA_SHM_HEADER_BYTES`.
            let seq = unsafe {
                let hdr = self.ptr as *const CameraShmHeader;
                std::ptr::read_volatile(std::ptr::addr_of!((*hdr).frame_seq))
            };
            fence(Ordering::Acquire);
            seq
        }

        /// Torn-free seqlock snapshot of the 64-byte SHM header with Acquire ordering on ARMv7 SMP.
        pub fn header(&self) -> CameraShmHeader {
            for _ in 0..3 {
                let seq1 = self.read_seq_acquire();
                // SAFETY: `self.ptr` is page-aligned (`mmap`) and covers the 64-byte header.
                let h = unsafe { std::ptr::read_volatile(self.ptr as *const CameraShmHeader) };
                fence(Ordering::Acquire);
                let seq2 = self.read_seq_acquire();
                if seq1 == seq2 && h.frame_seq == seq1 {
                    return h;
                }
            }
            fence(Ordering::Acquire);
            // SAFETY: Same as above.
            let h = unsafe { std::ptr::read_volatile(self.ptr as *const CameraShmHeader) };
            fence(Ordering::Acquire);
            h
        }

        /// Zero-copy lock-free access to the active 2-slot ping-pong RGB565 frame (`reserved[4] == 1`).
        pub fn with_rgb565_slot_if_active<F>(&self, mut upload: F) -> Option<u32>
        where
            F: FnMut(u32, u32, &[u8]),
        {
            for _ in 0..2 {
                let h = self.header();
                let layout = h.rgb565_slot_layout(self.len)?;
                // SAFETY: `rgb565_slot_layout` verified `byte_offset + byte_len <= self.len`.
                let slice = unsafe {
                    std::slice::from_raw_parts(self.ptr.add(layout.byte_offset), layout.byte_len)
                };
                upload(layout.width, layout.height, slice);
                fence(Ordering::Acquire);
                let seq_after = self.read_seq_acquire();
                if seq_after.wrapping_sub(layout.seq) < 2 {
                    return Some(layout.seq);
                }
            }
            None
        }

        /// Copy the latest live legacy single-slot 800x480 BGRA frame (`reserved[4] == 0`) into
        /// `dst`. Returns `Some(seq)` if active in legacy BGRA mode, or `None` otherwise.
        pub fn copy_frame_if_active(&self, dst: &mut [u32]) -> Option<u32> {
            if self.len < CAMERA_LEGACY_SHM_TOTAL_BYTES {
                return None;
            }
            let h = self.header();
            if h.magic != CAMERA_SHM_MAGIC
                || h.active != 1
                || h.frame_seq == 0
                || h.pixel_format() != Some(ShmPixelFormat::LegacyBgra8888)
            {
                return None;
            }
            let n = dst.len().min(CAMERA_MAX_W * CAMERA_MAX_H);
            // SAFETY: `self.len >= CAMERA_LEGACY_SHM_TOTAL_BYTES` and `n <= CAMERA_MAX_W * CAMERA_MAX_H`.
            unsafe {
                let src = self.ptr.add(CAMERA_SHM_HEADER_BYTES) as *const u32;
                std::ptr::copy_nonoverlapping(src, dst.as_mut_ptr(), n);
            }
            fence(Ordering::Acquire);
            Some(h.frame_seq)
        }
    }

    impl Drop for CameraShmReader {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` and `self.len` came from `libc::mmap` in `open_readonly`.
            unsafe {
                libc::munmap(self.ptr as *mut libc::c_void, self.len);
            }
        }
    }
}

#[cfg(unix)]
pub use unix_reader::CameraShmReader;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_shm_header_offsets_bounds_and_fail_closed_checks() {
        assert_eq!(
            core::mem::size_of::<CameraShmHeader>(),
            CAMERA_SHM_HEADER_BYTES
        );
        assert_eq!(core::mem::offset_of!(CameraShmHeader, reserved) + 8, 36);
        assert_eq!(core::mem::offset_of!(CameraShmHeader, reserved) + 12, 40);
        assert_eq!(core::mem::offset_of!(CameraShmHeader, reserved) + 16, 44);
        assert_eq!(core::mem::offset_of!(CameraShmHeader, reserved) + 20, 48);

        let mut hdr = CameraShmHeader {
            magic: CAMERA_SHM_MAGIC,
            active: 1,
            frame_seq: 42,
            width: 720,
            height: 480,
            fps_x10: 300,
            provider_kind: 3,
            reserved: [0; 9],
        };
        hdr.reserved[2] = 2;
        hdr.reserved[3] = 1;
        hdr.reserved[4] = 1;
        hdr.reserved[5] = SHM_RGB565_DEFAULT_SLOT_STRIDE as u32;

        let s1 = hdr
            .rgb565_slot_layout(SHM_RGB565_MIN_TOTAL_BYTES)
            .expect("slot 1 must validate");
        assert_eq!(s1.slot, 1);
        assert_eq!(s1.byte_offset, 4096 + SHM_RGB565_DEFAULT_SLOT_STRIDE);
        assert_eq!(s1.byte_len, 720 * 480 * 2);
        assert_eq!(
            hdr.rgb565_slot_layout(s1.byte_offset + s1.byte_len - 1),
            None
        );

        let mut bad = hdr;
        bad.reserved[4] = 2;
        assert_eq!(bad.pixel_format(), None);
        assert_eq!(bad.rgb565_slot_layout(CAMERA_LEGACY_SHM_TOTAL_BYTES), None);

        let mut bad = hdr;
        bad.reserved[5] = (720 * 480 * 2 - 1) as u32;
        assert_eq!(bad.rgb565_slot_layout(CAMERA_LEGACY_SHM_TOTAL_BYTES), None);

        let mut bad = hdr;
        bad.reserved[5] = u32::MAX;
        assert_eq!(bad.rgb565_slot_layout(CAMERA_LEGACY_SHM_TOTAL_BYTES), None);
    }

    #[cfg(unix)]
    #[test]
    fn camera_shm_reader_opens_readonly_and_reads_ping_pong_rgb565() {
        use std::io::{Seek, SeekFrom, Write};

        let path =
            std::path::PathBuf::from(format!("/tmp/gl-cam-shm-test-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("create camera shm fixture");
        f.set_len(SHM_RGB565_MIN_TOTAL_BYTES as u64).unwrap();
        let frame_bytes = 720 * 480 * 2;
        f.seek(SeekFrom::Start(SHM_PING_PONG_SLOT0_OFFSET as u64))
            .unwrap();
        f.write_all(&vec![0x22u8; frame_bytes]).unwrap();
        let hdr = CameraShmHeader {
            magic: CAMERA_SHM_MAGIC,
            active: 1,
            frame_seq: 7,
            width: 720,
            height: 480,
            fps_x10: 300,
            provider_kind: 3,
            reserved: [
                0,
                0,
                2,
                0,
                1,
                SHM_RGB565_DEFAULT_SLOT_STRIDE as u32,
                0,
                0,
                0,
            ],
        };
        let hdr_bytes: [u8; CAMERA_SHM_HEADER_BYTES] = unsafe { std::mem::transmute(hdr) };
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&hdr_bytes).unwrap();
        f.flush().unwrap();

        let reader = CameraShmReader::open_readonly(&path).expect("open readonly");
        let mut seen = (0u32, 0u32, 0usize, 0u8);
        let seq = reader.with_rgb565_slot_if_active(|w, h, bytes| {
            seen = (w, h, bytes.len(), bytes[0]);
        });
        assert_eq!(seq, Some(7));
        assert_eq!(seen, (720, 480, frame_bytes, 0x22));

        drop(reader);
        drop(f);
        let _ = std::fs::remove_file(&path);
    }
}
