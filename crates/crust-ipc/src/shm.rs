use std::fs::{self, File};
use std::mem::align_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, fence};

use memmap2::{Mmap, MmapMut, MmapOptions};
use tempfile::NamedTempFile;

use crate::error::IpcError;
use crate::protocol::Frame;

const SHM_MAGIC: [u8; 4] = *b"CSHM";
const SHM_VERSION: u32 = 1;
const HEADER_SIZE: usize = 64;
const SLOT_HEADER_SIZE: usize = 16;
const HEADER_WRITE_SEQ_OFFSET: usize = 16;

/// Parse a `shm://<path>` URI into a filesystem path.
pub fn parse_shm_uri(uri: &str) -> Result<PathBuf, IpcError> {
    let Some(rest) = uri.strip_prefix("shm://") else {
        return Err(IpcError::InvalidShmUri(uri.to_string()));
    };
    if rest.is_empty() {
        return Err(IpcError::InvalidShmUri(uri.to_string()));
    }
    Ok(PathBuf::from(rest))
}

/// Result of a lock-free non-blocking read from [`ShmRingReader`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// A complete frame was copied out cleanly.
    Frame(Frame),
    /// Reader is caught up with writer head.
    Empty,
    /// Writer wrapped around faster than reader; cursor resynchronized with `missed` frames skipped.
    OverrunGap {
        /// Number of frames skipped to resynchronize.
        missed: u64,
    },
}

fn slot_stride_for(slot_data_capacity: u32, path: &Path) -> Result<usize, IpcError> {
    let cap = usize::try_from(slot_data_capacity).map_err(|_| IpcError::CorruptShm {
        path: path.to_path_buf(),
        reason: "slot_data_capacity overflows usize".to_string(),
    })?;
    let raw = SLOT_HEADER_SIZE
        .checked_add(cap)
        .and_then(|v| v.checked_add(7))
        .ok_or_else(|| IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "slot stride calculation overflowed".to_string(),
        })?;
    Ok(raw & !7)
}

fn expected_shm_len(slot_count: u32, slot_stride: usize, path: &Path) -> Result<usize, IpcError> {
    let count = usize::try_from(slot_count).map_err(|_| IpcError::CorruptShm {
        path: path.to_path_buf(),
        reason: "slot_count overflows usize".to_string(),
    })?;
    let slots_bytes = count
        .checked_mul(slot_stride)
        .ok_or_else(|| IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "SHM slot table size overflowed".to_string(),
        })?;
    HEADER_SIZE
        .checked_add(slots_bytes)
        .ok_or_else(|| IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "SHM total size overflowed".to_string(),
        })
}

fn slot_offset(idx: usize, slot_stride: usize, path: &Path) -> Result<usize, IpcError> {
    idx.checked_mul(slot_stride)
        .and_then(|off| HEADER_SIZE.checked_add(off))
        .ok_or_else(|| IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "SHM slot offset overflowed".to_string(),
        })
}

fn committed_tag(seq: u64) -> u64 {
    seq.saturating_add(1).saturating_mul(2)
}

fn writing_tag(seq: u64) -> u64 {
    seq.saturating_mul(2).saturating_add(1)
}

fn atomic_u64_ref<'a>(
    bytes: &'a [u8],
    offset: usize,
    path: &Path,
) -> Result<&'a AtomicU64, IpcError> {
    let end = offset
        .checked_add(std::mem::size_of::<AtomicU64>())
        .ok_or_else(|| IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "atomic offset overflowed".to_string(),
        })?;
    if end > bytes.len() {
        return Err(IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "atomic offset out of bounds".to_string(),
        });
    }
    // SAFETY: `offset` is bounds-checked within `bytes`, so `bytes.as_ptr().add(offset)`
    // stays within the mapped allocation.
    let ptr = unsafe { bytes.as_ptr().add(offset) };
    if !(ptr as usize).is_multiple_of(align_of::<AtomicU64>()) {
        return Err(IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "unaligned AtomicU64 offset in mmap".to_string(),
        });
    }
    // SAFETY: `ptr` is bounds-checked within `bytes`, properly 8-byte aligned,
    // and valid for the lifetime `'a` of the immutable mmap borrow.
    Ok(unsafe { &*(ptr as *const AtomicU64) })
}

/// Single-writer `mmap`-backed circular ringbuffer under `var/run/`.
///
/// Writers never block on slow or crashed readers; slot generation tags (`AtomicU64`)
/// let readers detect overwrites lock-free.
pub struct ShmRingWriter {
    path: PathBuf,
    mmap: MmapMut,
    slot_count: u32,
    slot_data_capacity: u32,
    slot_stride: usize,
    next_seq: u64,
}

impl ShmRingWriter {
    /// Create or reinitialize a shared-memory ringbuffer file with `slot_count` slots.
    pub fn create(
        path: impl AsRef<Path>,
        slot_count: u32,
        slot_data_capacity: u32,
    ) -> Result<Self, IpcError> {
        let path = path.as_ref().to_path_buf();
        if slot_count < 2 || slot_data_capacity == 0 {
            return Err(IpcError::CorruptShm {
                path,
                reason: "slot_count must be >= 2 and slot_data_capacity > 0".to_string(),
            });
        }
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        fs::create_dir_all(parent)?;

        let slot_stride = slot_stride_for(slot_data_capacity, &path)?;
        let total_size = expected_shm_len(slot_count, slot_stride, &path)?;
        let total_size_u64 = u64::try_from(total_size).map_err(|_| IpcError::CorruptShm {
            path: path.clone(),
            reason: "SHM total size overflows u64".to_string(),
        })?;

        // Initialize and sync a fresh temp file in the target directory, then atomically
        // rename it over `path` so active readers keep their existing inode without SIGBUS.
        let tmp = NamedTempFile::new_in(parent)?;
        tmp.as_file().set_len(total_size_u64)?;

        // SAFETY: `tmp` was just resized to `total_size` and is exclusively initialized here
        // before being atomically persisted to `path`.
        let mut mmap = unsafe { MmapOptions::new().len(total_size).map_mut(tmp.as_file())? };
        mmap.fill(0);
        mmap[0..4].copy_from_slice(&SHM_MAGIC);
        mmap[4..8].copy_from_slice(&SHM_VERSION.to_le_bytes());
        mmap[8..12].copy_from_slice(&slot_count.to_le_bytes());
        mmap[12..16].copy_from_slice(&slot_data_capacity.to_le_bytes());
        mmap.flush()?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path).map_err(|err| err.error)?;

        Ok(Self {
            path,
            mmap,
            slot_count,
            slot_data_capacity,
            slot_stride,
            next_seq: 0,
        })
    }

    /// Write a frame into the next ring slot without blocking, returning its sequence number.
    pub fn write_frame(&mut self, frame: &Frame) -> Result<u64, IpcError> {
        let max = self.slot_data_capacity as usize;
        if frame.payload.len() > max {
            return Err(IpcError::FrameTooLarge {
                size: frame.payload.len(),
                max,
            });
        }

        let seq = self.next_seq;
        let idx = (seq % u64::from(self.slot_count)) as usize;
        let slot_off = slot_offset(idx, self.slot_stride, &self.path)?;

        // 1. Mark slot as in-progress with odd generation tag
        atomic_u64_ref(&self.mmap, slot_off, &self.path)?
            .store(writing_tag(seq), Ordering::Release);
        fence(Ordering::Release);

        // 2. Write slot metadata + payload
        let payload_len = frame.payload.len() as u32;
        self.mmap[slot_off + 8..slot_off + 10].copy_from_slice(&frame.topic_id.to_le_bytes());
        self.mmap[slot_off + 10] = frame.flags;
        self.mmap[slot_off + 11] = 0;
        self.mmap[slot_off + 12..slot_off + 16].copy_from_slice(&payload_len.to_le_bytes());
        let data_start =
            slot_off
                .checked_add(SLOT_HEADER_SIZE)
                .ok_or_else(|| IpcError::CorruptShm {
                    path: self.path.clone(),
                    reason: "SHM payload start offset overflowed".to_string(),
                })?;
        let data_end =
            data_start
                .checked_add(frame.payload.len())
                .ok_or_else(|| IpcError::CorruptShm {
                    path: self.path.clone(),
                    reason: "SHM payload end offset overflowed".to_string(),
                })?;
        self.mmap[data_start..data_end].copy_from_slice(&frame.payload);

        // 3. Publish slot commit tag and advance global write sequence
        atomic_u64_ref(&self.mmap, slot_off, &self.path)?
            .store(committed_tag(seq), Ordering::Release);
        atomic_u64_ref(&self.mmap, HEADER_WRITE_SEQ_OFFSET, &self.path)?
            .store(seq + 1, Ordering::Release);

        self.next_seq = seq + 1;
        Ok(seq)
    }

    /// Current committed sequence count written so far.
    pub fn write_seq(&self) -> u64 {
        self.next_seq
    }
}

/// Lock-free read-only `mmap` consumer attached to a [`ShmRingWriter`] backing file.
pub struct ShmRingReader {
    path: PathBuf,
    mmap: Mmap,
    slot_count: u32,
    slot_data_capacity: u32,
    slot_stride: usize,
    next_seq: u64,
}

impl ShmRingReader {
    /// Open an existing `mmap` ringbuffer file read-only (`PROT_READ | MAP_SHARED`).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, IpcError> {
        let path = path.as_ref().to_path_buf();
        let file = File::open(&path)?;
        // SAFETY: Reader opens the backing file read-only and synchronizes all slot accesses
        // via atomic release/acquire sequence tags.
        let mmap = unsafe { MmapOptions::new().map(&file)? };
        if mmap.len() < HEADER_SIZE {
            return Err(IpcError::CorruptShm {
                path,
                reason: "file smaller than 64-byte SHM header".to_string(),
            });
        }
        if mmap[0..4] != SHM_MAGIC {
            return Err(IpcError::CorruptShm {
                path,
                reason: "invalid SHM magic".to_string(),
            });
        }
        let version = u32::from_le_bytes([mmap[4], mmap[5], mmap[6], mmap[7]]);
        if version != SHM_VERSION {
            return Err(IpcError::CorruptShm {
                path,
                reason: format!("unsupported SHM version {version}"),
            });
        }
        let slot_count = u32::from_le_bytes([mmap[8], mmap[9], mmap[10], mmap[11]]);
        let slot_data_capacity = u32::from_le_bytes([mmap[12], mmap[13], mmap[14], mmap[15]]);
        if slot_count < 2 || slot_data_capacity == 0 {
            return Err(IpcError::CorruptShm {
                path,
                reason: "invalid slot geometry".to_string(),
            });
        }
        let slot_stride = slot_stride_for(slot_data_capacity, &path)?;
        let expected_len = expected_shm_len(slot_count, slot_stride, &path)?;
        if mmap.len() < expected_len {
            return Err(IpcError::CorruptShm {
                path,
                reason: format!(
                    "truncated SHM file: {} bytes < expected {expected_len}",
                    mmap.len()
                ),
            });
        }

        let head = atomic_u64_ref(&mmap, HEADER_WRITE_SEQ_OFFSET, &path)?.load(Ordering::Acquire);
        let start_seq = head.saturating_sub(u64::from(slot_count));

        Ok(Self {
            path,
            mmap,
            slot_count,
            slot_data_capacity,
            slot_stride,
            next_seq: start_seq,
        })
    }

    fn recover_overrun(head_atomic: &AtomicU64, cap: u64, next_seq: &mut u64) -> ReadOutcome {
        let seq = *next_seq;
        let new_head = head_atomic.load(Ordering::Acquire);
        let new_next = new_head.saturating_sub(cap).max(seq.saturating_add(1));
        let missed = new_next.saturating_sub(seq);
        *next_seq = new_next;
        ReadOutcome::OverrunGap { missed }
    }

    fn recover_or_corrupt(
        head_atomic: &AtomicU64,
        slot_seq_atomic: &AtomicU64,
        expected: u64,
        cap: u64,
        next_seq: &mut u64,
        path: &Path,
        reason: String,
    ) -> Result<ReadOutcome, IpcError> {
        fence(Ordering::Acquire);
        if slot_seq_atomic.load(Ordering::Acquire) != expected {
            return Ok(Self::recover_overrun(head_atomic, cap, next_seq));
        }
        Err(IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason,
        })
    }

    /// Attempt to read the next frame without blocking or acquiring locks.
    pub fn try_read(&mut self) -> Result<ReadOutcome, IpcError> {
        let head_atomic = atomic_u64_ref(&self.mmap, HEADER_WRITE_SEQ_OFFSET, &self.path)?;
        let head = head_atomic.load(Ordering::Acquire);
        if self.next_seq >= head {
            return Ok(ReadOutcome::Empty);
        }

        let cap = u64::from(self.slot_count);
        if head - self.next_seq > cap {
            let new_next = head - cap;
            let missed = new_next - self.next_seq;
            self.next_seq = new_next;
            return Ok(ReadOutcome::OverrunGap { missed });
        }

        let seq = self.next_seq;
        let idx = (seq % cap) as usize;
        let slot_off = slot_offset(idx, self.slot_stride, &self.path)?;
        let slot_seq_atomic = atomic_u64_ref(&self.mmap, slot_off, &self.path)?;

        let expected = committed_tag(seq);
        let pre_tag = slot_seq_atomic.load(Ordering::Acquire);
        if pre_tag != expected {
            return Ok(Self::recover_overrun(head_atomic, cap, &mut self.next_seq));
        }

        let topic_id = u16::from_le_bytes([self.mmap[slot_off + 8], self.mmap[slot_off + 9]]);
        let flags = self.mmap[slot_off + 10];
        let payload_len = u32::from_le_bytes([
            self.mmap[slot_off + 12],
            self.mmap[slot_off + 13],
            self.mmap[slot_off + 14],
            self.mmap[slot_off + 15],
        ]) as usize;

        if payload_len > self.slot_data_capacity as usize {
            return Self::recover_or_corrupt(
                head_atomic,
                slot_seq_atomic,
                expected,
                cap,
                &mut self.next_seq,
                &self.path,
                format!("slot payload length {payload_len} exceeds capacity"),
            );
        }

        let Some(data_start) = slot_off.checked_add(SLOT_HEADER_SIZE) else {
            return Err(IpcError::CorruptShm {
                path: self.path.clone(),
                reason: "slot payload start offset overflowed".to_string(),
            });
        };
        let Some(data_end) = data_start.checked_add(payload_len) else {
            return Self::recover_or_corrupt(
                head_atomic,
                slot_seq_atomic,
                expected,
                cap,
                &mut self.next_seq,
                &self.path,
                "slot payload end offset overflowed".to_string(),
            );
        };
        let Some(payload_slice) = self.mmap.get(data_start..data_end) else {
            return Self::recover_or_corrupt(
                head_atomic,
                slot_seq_atomic,
                expected,
                cap,
                &mut self.next_seq,
                &self.path,
                "slot payload range out of bounds".to_string(),
            );
        };
        let payload = payload_slice.to_vec();

        fence(Ordering::Acquire);
        if slot_seq_atomic.load(Ordering::Acquire) != expected {
            return Ok(Self::recover_overrun(head_atomic, cap, &mut self.next_seq));
        }

        self.next_seq = seq + 1;
        Ok(ReadOutcome::Frame(Frame {
            topic_id,
            flags,
            payload,
        }))
    }

    /// Next sequence number this reader expects to consume.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{FLAG_NONE, TOPIC_WAVEFORM};
    use tempfile::TempDir;

    #[test]
    fn single_slot_contention_recovers_oldest_valid_slot_instead_of_discarding_buffer() {
        let dir = TempDir::new().expect("tempdir");
        let shm_path = dir.path().join("race.shm");

        let mut writer = ShmRingWriter::create(&shm_path, 8, 64).expect("create");
        for i in 0..8u32 {
            writer
                .write_frame(&Frame {
                    topic_id: TOPIC_WAVEFORM,
                    flags: FLAG_NONE,
                    payload: format!("pkt-{i}").into_bytes(),
                })
                .expect("write");
        }

        let mut reader = ShmRingReader::open(&shm_path).expect("open");
        assert_eq!(reader.next_seq(), 0);

        // Simulate writer beginning to overwrite slot 0 (seq = 8) while head is still 8:
        // slots 1..8 remain intact and must not be discarded.
        let slot0_off = slot_offset(0, writer.slot_stride, &shm_path).expect("slot 0 offset");
        atomic_u64_ref(&writer.mmap, slot0_off, &shm_path)
            .expect("slot 0 atomic")
            .store(writing_tag(8), Ordering::Release);

        assert_eq!(
            reader.try_read().expect("overrun gap"),
            ReadOutcome::OverrunGap { missed: 1 }
        );
        assert_eq!(reader.next_seq(), 1);

        for i in 1..8u32 {
            match reader.try_read().expect("read surviving slot") {
                ReadOutcome::Frame(frame) => {
                    assert_eq!(frame.payload, format!("pkt-{i}").as_bytes());
                }
                other => panic!("expected pkt-{i}, got {other:?}"),
            }
        }
        assert_eq!(reader.try_read().expect("caught up"), ReadOutcome::Empty);
    }
}
