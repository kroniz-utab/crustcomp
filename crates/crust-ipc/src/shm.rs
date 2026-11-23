use std::fs::{self, File, OpenOptions};
use std::mem::align_of;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering, fence};

use memmap2::{Mmap, MmapMut, MmapOptions};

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

fn slot_stride_for(slot_data_capacity: u32) -> usize {
    let raw = SLOT_HEADER_SIZE + slot_data_capacity as usize;
    (raw + 7) & !7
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
    if offset + std::mem::size_of::<AtomicU64>() > bytes.len() {
        return Err(IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "atomic offset out of bounds".to_string(),
        });
    }
    let ptr = bytes.as_ptr();
    let addr = (ptr as usize) + offset;
    if !addr.is_multiple_of(align_of::<AtomicU64>()) {
        return Err(IpcError::CorruptShm {
            path: path.to_path_buf(),
            reason: "unaligned AtomicU64 offset in mmap".to_string(),
        });
    }
    // SAFETY: `addr` is bounds-checked within `bytes`, properly 8-byte aligned,
    // and valid for the lifetime `'a` of the immutable mmap borrow.
    Ok(unsafe { &*(addr as *const AtomicU64) })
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
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let slot_stride = slot_stride_for(slot_data_capacity);
        let total_size = HEADER_SIZE + (slot_count as usize) * slot_stride;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        file.set_len(total_size as u64)?;

        // SAFETY: `file` was just resized to `total_size` and is exclusively initialized here
        // before any readers open it.
        let mut mmap = unsafe { MmapOptions::new().len(total_size).map_mut(&file)? };
        mmap.fill(0);
        mmap[0..4].copy_from_slice(&SHM_MAGIC);
        mmap[4..8].copy_from_slice(&SHM_VERSION.to_le_bytes());
        mmap[8..12].copy_from_slice(&slot_count.to_le_bytes());
        mmap[12..16].copy_from_slice(&slot_data_capacity.to_le_bytes());
        mmap.flush()?;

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
        let slot_off = HEADER_SIZE + idx * self.slot_stride;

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
        let data_start = slot_off + SLOT_HEADER_SIZE;
        self.mmap[data_start..data_start + frame.payload.len()].copy_from_slice(&frame.payload);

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
        let slot_stride = slot_stride_for(slot_data_capacity);
        let expected_len = HEADER_SIZE + (slot_count as usize) * slot_stride;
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
        let slot_off = HEADER_SIZE + idx * self.slot_stride;
        let slot_seq_atomic = atomic_u64_ref(&self.mmap, slot_off, &self.path)?;

        let expected = committed_tag(seq);
        let pre_tag = slot_seq_atomic.load(Ordering::Acquire);
        if pre_tag != expected {
            let new_head = head_atomic.load(Ordering::Acquire);
            let missed = new_head.saturating_sub(self.next_seq);
            self.next_seq = new_head;
            return Ok(ReadOutcome::OverrunGap { missed });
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
            fence(Ordering::Acquire);
            let post_tag = slot_seq_atomic.load(Ordering::Acquire);
            if post_tag != expected {
                let new_head = head_atomic.load(Ordering::Acquire);
                let missed = new_head.saturating_sub(self.next_seq);
                self.next_seq = new_head;
                return Ok(ReadOutcome::OverrunGap { missed });
            }
            return Err(IpcError::CorruptShm {
                path: self.path.clone(),
                reason: format!("slot payload length {payload_len} exceeds capacity"),
            });
        }

        let data_start = slot_off + SLOT_HEADER_SIZE;
        let payload = self.mmap[data_start..data_start + payload_len].to_vec();

        fence(Ordering::Acquire);
        let post_tag = slot_seq_atomic.load(Ordering::Acquire);
        if post_tag != expected {
            let new_head = head_atomic.load(Ordering::Acquire);
            let missed = new_head.saturating_sub(self.next_seq);
            self.next_seq = new_head;
            return Ok(ReadOutcome::OverrunGap { missed });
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
