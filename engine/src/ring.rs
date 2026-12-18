//! Lock-free single-producer / single-consumer ring buffer of `f32` samples.
//!
//! The memory layout is a `#[repr(C)]` header followed by the sample array,
//! so the same structure can live in ordinary heap memory (Phase 1: capture
//! thread to render thread) or in a shared-memory section mapped by both the
//! engine and the virtual-microphone driver (Phase 2).
//!
//! The layout is shared with the driver (`driver/Source/Utilities/hushring.h`);
//! both sides assert the same field offsets in their tests.
//!
//! Read and write positions are monotonically increasing 64-bit counters;
//! the capacity is a power of two so indices are `pos & mask`. The producer
//! only writes `write_pos`, the consumer only writes `read_pos`, and each
//! publishes with release / observes with acquire ordering.

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// "HWRB" in little-endian.
pub const RING_MAGIC: u32 = 0x4252_5748;
/// Layout version of [`RingHeader`].
pub const RING_VERSION: u32 = 1;

/// Shared header. Each position lives on its own cache line.
#[repr(C, align(64))]
pub struct RingHeader {
    pub magic: u32,
    pub version: u32,
    /// Capacity in samples (power of two).
    pub capacity: u32,
    /// Sample rate of the stream in Hz.
    pub sample_rate: u32,
    _pad0: [u8; 48],
    /// Total samples ever written (owned by the producer).
    pub write_pos: AtomicU64,
    _pad1: [u8; 56],
    /// Total samples ever read (owned by the consumer).
    pub read_pos: AtomicU64,
    /// Times the consumer ran dry (owned by the consumer).
    pub consumer_underruns: AtomicU64,
    /// Times the consumer dropped data to bound latency (owned by the consumer).
    pub consumer_trims: AtomicU64,
    /// 1 while the consumer is reading (e.g. an app has "Hushwave Mic" open).
    pub consumer_active: AtomicU32,
    _pad2: [u8; 36],
}

/// Byte offset of the sample array from the start of the header.
pub const RING_DATA_OFFSET: usize = core::mem::size_of::<RingHeader>();

/// Total bytes needed for a ring of `capacity` samples.
pub const fn ring_bytes(capacity: usize) -> usize {
    RING_DATA_OFFSET + capacity * core::mem::size_of::<f32>()
}

/// Keeps the memory behind a ring alive while either end exists.
type Owner = Arc<dyn Send + Sync>;

/// Heap-backed ring storage.
struct HeapRing {
    base: *mut u8,
    layout: Layout,
}

// SAFETY: the storage is only accessed through the producer/consumer
// protocol, which synchronises via the atomics in the header.
unsafe impl Send for HeapRing {}
unsafe impl Sync for HeapRing {}

impl Drop for HeapRing {
    fn drop(&mut self) {
        // SAFETY: allocated in `ring_pair` with exactly this layout.
        unsafe { dealloc(self.base, self.layout) };
    }
}

/// Raw view of a ring, shared by both ends.
#[derive(Clone, Copy)]
struct RawRing {
    header: *const RingHeader,
    data: *mut f32,
    capacity: u64,
    mask: u64,
}

impl RawRing {
    #[inline(always)]
    fn header(&self) -> &RingHeader {
        // SAFETY: the header pointer is valid for the lifetime of the owner
        // that each end keeps alive.
        unsafe { &*self.header }
    }
}

/// Error creating a ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingError {
    /// Capacity must be a power of two between 64 and 2^24 samples.
    BadCapacity(usize),
    /// The allocator returned null.
    OutOfMemory,
}

impl core::fmt::Display for RingError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            RingError::BadCapacity(c) => {
                write!(f, "ring capacity {c} is not a power of two in 64..=16M")
            }
            RingError::OutOfMemory => write!(f, "out of memory allocating ring buffer"),
        }
    }
}

impl std::error::Error for RingError {}

/// Writing end.
pub struct Producer {
    raw: RawRing,
    _owner: Owner,
}

/// Reading end.
pub struct Consumer {
    raw: RawRing,
    _owner: Owner,
}

/// Read-only view of a ring's counters, usable from any thread (stats).
#[derive(Clone)]
pub struct RingMonitor {
    raw: RawRing,
    _owner: Owner,
}

// SAFETY: each end is used by exactly one thread at a time; shared state is
// synchronised through atomics. The monitor only performs atomic loads.
unsafe impl Send for Producer {}
unsafe impl Send for Consumer {}
unsafe impl Send for RingMonitor {}
unsafe impl Sync for RingMonitor {}

/// Snapshot of a ring's counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingStatus {
    /// Samples written but not yet read.
    pub fill: usize,
    pub consumer_active: bool,
    pub consumer_underruns: u64,
    pub consumer_trims: u64,
}

impl RingMonitor {
    pub fn status(&self) -> RingStatus {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Acquire);
        RingStatus {
            fill: w.wrapping_sub(r).min(self.raw.capacity) as usize,
            consumer_active: h.consumer_active.load(Ordering::Relaxed) != 0,
            consumer_underruns: h.consumer_underruns.load(Ordering::Relaxed),
            consumer_trims: h.consumer_trims.load(Ordering::Relaxed),
        }
    }
}

/// Allocate a heap ring of `capacity` samples and split it into its two ends.
pub fn ring_pair(capacity: usize, sample_rate: u32) -> Result<(Producer, Consumer), RingError> {
    if !capacity.is_power_of_two() || !(64..=(1 << 24)).contains(&capacity) {
        return Err(RingError::BadCapacity(capacity));
    }
    let layout = Layout::from_size_align(ring_bytes(capacity), 64)
        .map_err(|_| RingError::BadCapacity(capacity))?;
    // SAFETY: layout has non-zero size.
    let base = unsafe { alloc_zeroed(layout) };
    if base.is_null() {
        return Err(RingError::OutOfMemory);
    }
    let header = base as *mut RingHeader;
    // SAFETY: freshly allocated, suitably aligned, zeroed memory; atomics
    // are valid when zero-initialised.
    unsafe {
        (*header).magic = RING_MAGIC;
        (*header).version = RING_VERSION;
        (*header).capacity = capacity as u32;
        (*header).sample_rate = sample_rate;
    }
    let owner: Owner = Arc::new(HeapRing { base, layout });
    let raw = RawRing {
        header,
        // SAFETY: the data area follows the header inside the allocation.
        data: unsafe { base.add(RING_DATA_OFFSET) } as *mut f32,
        capacity: capacity as u64,
        mask: capacity as u64 - 1,
    };
    Ok((
        Producer {
            raw,
            _owner: owner.clone(),
        },
        Consumer { raw, _owner: owner },
    ))
}

impl Producer {
    /// Wrap an existing, initialised ring in memory owned by `owner`.
    ///
    /// # Safety
    /// `base` must point to at least `ring_bytes(capacity)` bytes, 64-byte
    /// aligned, laid out as [`RingHeader`] + samples, that stay valid while
    /// `owner` is alive, and no other producer may write to it.
    pub unsafe fn from_raw(
        base: *mut u8,
        capacity: usize,
        owner: Owner,
    ) -> Result<Self, RingError> {
        if !capacity.is_power_of_two() || !(64..=(1 << 24)).contains(&capacity) {
            return Err(RingError::BadCapacity(capacity));
        }
        Ok(Producer {
            raw: RawRing {
                header: base as *const RingHeader,
                // SAFETY: guaranteed by the caller.
                data: unsafe { base.add(RING_DATA_OFFSET) } as *mut f32,
                capacity: capacity as u64,
                mask: capacity as u64 - 1,
            },
            _owner: owner,
        })
    }

    /// A monitor for this ring's counters.
    pub fn monitor(&self) -> RingMonitor {
        RingMonitor {
            raw: self.raw,
            _owner: self._owner.clone(),
        }
    }

    /// True while the consumer reports that it is reading.
    pub fn consumer_active(&self) -> bool {
        self.raw.header().consumer_active.load(Ordering::Relaxed) != 0
    }

    /// Capacity in samples.
    pub fn capacity(&self) -> usize {
        self.raw.capacity as usize
    }

    /// Samples that can be written without overwriting unread data.
    pub fn free(&self) -> usize {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Relaxed);
        let r = h.read_pos.load(Ordering::Acquire);
        (self.raw.capacity - w.wrapping_sub(r).min(self.raw.capacity)) as usize
    }

    /// Driver stress test only: store an arbitrary `write_pos`, as a buggy
    /// or hostile process that maps the shared ring could. The consumer
    /// must survive any value.
    pub fn stress_set_write_pos(&mut self, pos: u64) {
        self.raw.header().write_pos.store(pos, Ordering::Release);
    }

    /// Current `write_pos` (see [`Self::stress_set_write_pos`]).
    pub fn stress_write_pos(&self) -> u64 {
        self.raw.header().write_pos.load(Ordering::Relaxed)
    }

    /// Driver stress test only: make the ring empty and writable again
    /// after [`Self::stress_set_write_pos`] by moving `write_pos` to the
    /// consumer's `read_pos`.
    pub fn stress_resync(&mut self) {
        let h = self.raw.header();
        let r = h.read_pos.load(Ordering::Acquire);
        h.write_pos.store(r, Ordering::Release);
    }

    /// Write as many samples as fit; returns the number written.
    pub fn write(&mut self, src: &[f32]) -> usize {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Relaxed);
        let r = h.read_pos.load(Ordering::Acquire);
        let used = w.wrapping_sub(r).min(self.raw.capacity);
        let n = (src.len() as u64).min(self.raw.capacity - used) as usize;
        if n == 0 {
            return 0;
        }
        let idx = (w & self.raw.mask) as usize;
        let first = n.min(self.raw.capacity as usize - idx);
        // SAFETY: indices are within the data area, and the consumer does
        // not read slots in [w, w + n) until write_pos is published below.
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), self.raw.data.add(idx), first);
            if n > first {
                core::ptr::copy_nonoverlapping(src.as_ptr().add(first), self.raw.data, n - first);
            }
        }
        h.write_pos
            .store(w.wrapping_add(n as u64), Ordering::Release);
        n
    }
}

impl Consumer {
    /// Capacity in samples.
    pub fn capacity(&self) -> usize {
        self.raw.capacity as usize
    }

    /// Samples ready to read.
    pub fn available(&self) -> usize {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Relaxed);
        w.wrapping_sub(r).min(self.raw.capacity) as usize
    }

    /// Read up to `dst.len()` samples; returns the number read.
    pub fn read(&mut self, dst: &mut [f32]) -> usize {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r).min(self.raw.capacity);
        let n = (dst.len() as u64).min(avail) as usize;
        if n == 0 {
            return 0;
        }
        let idx = (r & self.raw.mask) as usize;
        let first = n.min(self.raw.capacity as usize - idx);
        // SAFETY: the producer published these slots with release ordering
        // and will not overwrite them until read_pos advances.
        unsafe {
            core::ptr::copy_nonoverlapping(self.raw.data.add(idx), dst.as_mut_ptr(), first);
            if n > first {
                core::ptr::copy_nonoverlapping(
                    self.raw.data,
                    dst.as_mut_ptr().add(first),
                    n - first,
                );
            }
        }
        h.read_pos
            .store(r.wrapping_add(n as u64), Ordering::Release);
        n
    }

    /// Discard up to `n` samples (used to bound latency); returns the number
    /// discarded.
    pub fn skip(&mut self, n: usize) -> usize {
        let h = self.raw.header();
        let w = h.write_pos.load(Ordering::Acquire);
        let r = h.read_pos.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r).min(self.raw.capacity);
        let n = (n as u64).min(avail);
        h.read_pos.store(r.wrapping_add(n), Ordering::Release);
        n as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stress_resync_recovers_from_a_scribbled_write_pos() {
        let (mut p, mut c) = ring_pair(64, 48_000).unwrap();
        assert_eq!(p.write(&[0.5; 10]), 10);
        let mut out = [0.0f32; 10];
        assert_eq!(c.read(&mut out), 10);
        // write_pos behind read_pos: the ring looks full to the producer.
        p.stress_set_write_pos(p.stress_write_pos().wrapping_sub(5));
        assert_eq!(p.write(&[0.25; 4]), 0);
        p.stress_resync();
        assert_eq!(p.write(&[0.25; 4]), 4);
        assert_eq!(c.read(&mut out), 4);
        assert_eq!(&out[..4], &[0.25; 4]);
    }

    #[test]
    fn header_layout_is_stable() {
        // Must match driver/Source/Utilities/hushring.h (checked by
        // driver/test/test_hushring.cpp on the C++ side).
        assert_eq!(core::mem::offset_of!(RingHeader, magic), 0);
        assert_eq!(core::mem::offset_of!(RingHeader, capacity), 8);
        assert_eq!(core::mem::offset_of!(RingHeader, sample_rate), 12);
        assert_eq!(core::mem::offset_of!(RingHeader, write_pos), 64);
        assert_eq!(core::mem::offset_of!(RingHeader, read_pos), 128);
        assert_eq!(core::mem::offset_of!(RingHeader, consumer_underruns), 136);
        assert_eq!(core::mem::offset_of!(RingHeader, consumer_trims), 144);
        assert_eq!(core::mem::offset_of!(RingHeader, consumer_active), 152);
        assert_eq!(core::mem::size_of::<RingHeader>(), 192);
        assert_eq!(core::mem::align_of::<RingHeader>(), 64);
        assert_eq!(RING_DATA_OFFSET % 64, 0);
    }

    #[test]
    fn rejects_bad_capacity() {
        assert!(ring_pair(100, 48_000).is_err());
        assert!(ring_pair(32, 48_000).is_err());
        assert!(ring_pair(1024, 48_000).is_ok());
    }

    #[test]
    fn wraps_and_bounds() {
        let (mut p, mut c) = ring_pair(64, 48_000).expect("ring");
        let a: Vec<f32> = (0..50).map(|i| i as f32).collect();
        assert_eq!(p.write(&a), 50);
        let mut out = [0.0f32; 40];
        assert_eq!(c.read(&mut out), 40);
        assert_eq!(&out[..], &a[..40]);
        let b: Vec<f32> = (50..120).map(|i| i as f32).collect();
        // 10 unread + 54 free.
        assert_eq!(p.write(&b), 54);
        assert_eq!(p.free(), 0);
        let mut all = vec![0.0f32; 64];
        assert_eq!(c.read(&mut all), 64);
        let expect: Vec<f32> = (40..104).map(|i| i as f32).collect();
        assert_eq!(all, expect);
        assert_eq!(c.available(), 0);
        assert_eq!(c.read(&mut all), 0);
    }

    #[test]
    fn monitor_reports_consumer_state() {
        let (mut p, mut c) = ring_pair(64, 48_000).expect("ring");
        let m = p.monitor();
        p.write(&[0.0; 10]);
        assert_eq!(m.status().fill, 10);
        assert!(!p.consumer_active());
        let mut o = [0.0f32; 4];
        c.read(&mut o);
        assert_eq!(m.status().fill, 6);
    }

    #[test]
    fn skip_discards() {
        let (mut p, mut c) = ring_pair(64, 48_000).expect("ring");
        p.write(&[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(c.skip(3), 3);
        let mut o = [0.0f32; 4];
        assert_eq!(c.read(&mut o), 1);
        assert_eq!(o[0], 4.0);
        assert_eq!(c.skip(10), 0);
    }

    #[test]
    fn concurrent_stream_is_ordered_and_complete() {
        let (mut p, mut c) = ring_pair(256, 48_000).expect("ring");
        const TOTAL: usize = 2_000_000;
        let producer = std::thread::spawn(move || {
            let mut next = 0usize;
            let mut buf = [0.0f32; 37];
            while next < TOTAL {
                let n = buf.len().min(TOTAL - next);
                for (i, b) in buf.iter_mut().take(n).enumerate() {
                    *b = ((next + i) % 1_000_003) as f32;
                }
                let w = p.write(&buf[..n]);
                next += w;
                if w == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut expected = 0usize;
        let mut buf = [0.0f32; 53];
        while expected < TOTAL {
            let n = c.read(&mut buf);
            for &v in &buf[..n] {
                assert_eq!(v, (expected % 1_000_003) as f32);
                expected += 1;
            }
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().expect("producer thread");
    }
}
