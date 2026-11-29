//! An in-memory stand-in for the nonblocking TAP file descriptor.
//!
//! Two single-producer, single-consumer frame rings connect the client thread
//! to the peer thread. Each client call can spin for a configured time to stand
//! in for the system call it replaces, so stacks that make more calls pay for
//! them as they would on a real TAP.
use std::cell::UnsafeCell;
use std::io::{self, IoSlice, Read, Write};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const FRAME: usize = 1514;
/// Every payload byte the peer sends. Slots start out filled with it, so the
/// peer only rewrites the bytes a header may have covered before.
pub const PAYLOAD: u8 = 0x5a;
/// No frame header the peer writes reaches past this offset.
pub const HEADERS_END: usize = 128;

/// One end of a ring: its own position, and the last position of the other
/// end it saw. Rereading the other end only when the ring looks full or empty
/// keeps the two cores from trading this cache line on every frame.
#[repr(align(128))]
struct End {
    position: AtomicUsize,
    seen: UnsafeCell<usize>,
}

impl End {
    fn new() -> Self {
        Self {
            position: AtomicUsize::new(0),
            seen: UnsafeCell::new(0),
        }
    }
}

struct Slot {
    len: usize,
    data: [u8; FRAME],
}

pub struct Ring {
    slots: Box<[UnsafeCell<Slot>]>,
    consumer: End,
    producer: End,
}

// SAFETY: one producer writes a slot before publishing it with its position,
// and one consumer reads it before releasing it with its own. Each `seen` is
// only touched by the end it belongs to.
unsafe impl Sync for Ring {}

impl Ring {
    fn new(capacity: usize) -> Self {
        let slots = (0..capacity)
            .map(|_| {
                UnsafeCell::new(Slot {
                    len: 0,
                    data: [PAYLOAD; FRAME],
                })
            })
            .collect();
        Self {
            slots,
            consumer: End::new(),
            producer: End::new(),
        }
    }

    /// Producer side: free slots, rereading the consumer when few look free.
    pub fn room(&self) -> usize {
        let tail = self.producer.position.load(Ordering::Relaxed);
        // SAFETY: only the producer touches its `seen`.
        let head = unsafe { &mut *self.producer.seen.get() };
        if self.slots.len() - (tail - *head) <= 16 {
            *head = self.consumer.position.load(Ordering::Acquire);
        }
        self.slots.len() - (tail - *head)
    }

    /// Producer side. `fill` writes a frame and returns its length.
    pub fn push(&self, fill: impl FnOnce(&mut [u8; FRAME]) -> usize) -> bool {
        let tail = self.producer.position.load(Ordering::Relaxed);
        // SAFETY: only the producer touches its `seen`.
        let head = unsafe { &mut *self.producer.seen.get() };
        if tail - *head == self.slots.len() {
            *head = self.consumer.position.load(Ordering::Acquire);
            if tail - *head == self.slots.len() {
                return false;
            }
        }
        // SAFETY: the consumer does not touch slots past its position.
        let slot = unsafe { &mut *self.slots[tail % self.slots.len()].get() };
        slot.len = fill(&mut slot.data);
        self.producer.position.store(tail + 1, Ordering::Release);
        true
    }

    /// Consumer side.
    pub fn pop<R>(&self, read: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let head = self.consumer.position.load(Ordering::Relaxed);
        // SAFETY: only the consumer touches its `seen`.
        let tail = unsafe { &mut *self.consumer.seen.get() };
        if head == *tail {
            *tail = self.producer.position.load(Ordering::Acquire);
            if head == *tail {
                return None;
            }
        }
        // SAFETY: the producer does not touch slots between the two positions.
        let slot = unsafe { &*self.slots[head % self.slots.len()].get() };
        let result = read(&slot.data[..slot.len]);
        self.consumer.position.store(head + 1, Ordering::Release);
        Some(result)
    }
}

/// Frames the client sends. Linux accepts TAP writes into its backlog.
pub static TO_PEER: LazyLock<Ring> = LazyLock::new(|| Ring::new(1024));
/// Frames the client receives. Linux TAP's default queue holds 500 frames.
pub static TO_CLIENT: LazyLock<Ring> = LazyLock::new(|| Ring::new(500));

pub static READS: AtomicU64 = AtomicU64::new(0);
pub static EMPTY_READS: AtomicU64 = AtomicU64::new(0);
pub static WRITES: AtomicU64 = AtomicU64::new(0);
pub static FULL_WRITES: AtomicU64 = AtomicU64::new(0);

struct Cost {
    read: u64,
    empty: u64,
    write: u64,
}

static COST: LazyLock<Cost> = LazyLock::new(|| {
    let ns = |name: &str| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    Cost {
        read: ns("INPROC_READ_NS"),
        empty: ns("INPROC_EMPTY_NS"),
        write: ns("INPROC_WRITE_NS"),
    }
});

/// A delay is a fixed number of loop iterations, about 3 per nanosecond on the
/// M1 Max this was written on. Reading the clock inside the delay would round
/// it to the clock's 41.67 ns tick on macOS, and calibrating each process
/// would carry that process's clock speed into every delay. A fixed count costs
/// every stack the same work, whatever the clock speed.
const LOOPS_PER_NS: u64 = 3;

#[inline(never)]
fn loops(count: u64) {
    for i in 0..count {
        std::hint::black_box(i);
    }
}

fn spin(ns: u64) {
    if ns != 0 {
        loops(ns * LOOPS_PER_NS);
    }
}

fn read_frame(buffer: &mut [u8]) -> Option<usize> {
    READS.fetch_add(1, Ordering::Relaxed);
    let got = TO_CLIENT.pop(|frame| {
        let len = frame.len().min(buffer.len());
        buffer[..len].copy_from_slice(&frame[..len]);
        len
    });
    match got {
        Some(_) => spin(COST.read),
        None => {
            EMPTY_READS.fetch_add(1, Ordering::Relaxed);
            spin(COST.empty);
        }
    }
    got
}

fn write_frame(parts: &[&[u8]]) -> Option<usize> {
    WRITES.fetch_add(1, Ordering::Relaxed);
    spin(COST.write);
    let total: usize = parts.iter().map(|p| p.len()).sum();
    assert!(total <= FRAME, "frame of {total} bytes");
    let sent = TO_PEER.push(|slot| {
        let mut at = 0;
        for part in parts {
            slot[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        at
    });
    if sent {
        Some(total)
    } else {
        FULL_WRITES.fetch_add(1, Ordering::Relaxed);
        None
    }
}

/// The client's handle, shaped like the `File` the TAP adapter uses.
pub struct File;

impl Read for File {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        read_frame(buffer).ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }
}

impl Write for File {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        write_frame(&[buffer]).ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }

    fn write_vectored(&mut self, slices: &[IoSlice<'_>]) -> io::Result<usize> {
        let mut parts: [&[u8]; 4] = [&[]; 4];
        for (part, slice) in parts.iter_mut().zip(slices) {
            *part = slice;
        }
        write_frame(&parts[..slices.len()]).ok_or_else(|| io::ErrorKind::WouldBlock.into())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[repr(C)]
pub struct IoVec {
    base: *const u8,
    len: usize,
}

/// `read(2)` for the lwIP adapter: -1 means EAGAIN.
#[unsafe(no_mangle)]
pub extern "C" fn faketap_read(buffer: *mut u8, len: usize) -> isize {
    // SAFETY: the C caller passes a writable buffer of `len` bytes.
    let buffer = unsafe { std::slice::from_raw_parts_mut(buffer, len) };
    read_frame(buffer).map_or(-1, |n| n as isize)
}

/// `writev(2)` for the lwIP adapter: -1 means EAGAIN.
#[unsafe(no_mangle)]
pub extern "C" fn faketap_writev(iov: *const IoVec, count: i32) -> isize {
    // SAFETY: the C caller passes `count` valid iovecs.
    let iov = unsafe { std::slice::from_raw_parts(iov, count as usize) };
    let mut parts: [&[u8]; 64] = [&[]; 64];
    for (part, v) in parts.iter_mut().zip(iov) {
        // SAFETY: each iovec describes a readable pbuf payload.
        *part = unsafe { std::slice::from_raw_parts(v.base, v.len) };
    }
    write_frame(&parts[..iov.len()]).map_or(-1, |n| n as isize)
}
