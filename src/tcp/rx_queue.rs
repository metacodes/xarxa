//! In-order received segments kept in their packet buffers (feature `tcp-rx-zero-copy`).
//!
//! The stream reads from these buffers first, then from the socket's receive
//! buffer. A segment is only kept here while that buffer is empty, so the
//! order is always the same.

use crate::buffers::Buf;
use crate::config::TCP_RX_BUF_COUNT;
use crate::storage::BoundedDeque;

/// Payloads smaller than this are copied: a pool buffer held for a few octets
/// is mostly empty.
pub(super) const MIN_KEPT_PAYLOAD: usize = 512;

#[derive(Debug, Default)]
pub(super) struct RxQueue {
    /// Each buffer holds one payload, and nothing else.
    bufs: BoundedDeque<Buf, TCP_RX_BUF_COUNT>,
    /// Octets of the front buffer already read.
    read: usize,
    /// Octets not yet read, including a deferred payload.
    len: usize,
    /// A payload the socket accepted without copying. The stack hands over its
    /// buffer right after processing the segment, or copies it.
    deferred: usize,
}

impl RxQueue {
    /// Octets not yet read.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether a payload of `len` octets can be kept rather than copied.
    pub(super) fn can_keep(&self, len: usize) -> bool {
        len >= MIN_KEPT_PAYLOAD && self.deferred == 0 && self.bufs.len() < TCP_RX_BUF_COUNT
    }

    /// Count a payload whose buffer comes next, with [`keep`](Self::keep).
    pub(super) fn defer(&mut self, len: usize) {
        debug_assert!(self.can_keep(len));
        self.deferred = len;
        self.len += len;
    }

    /// The deferred payload's length, zero if none. Clears it.
    pub(super) fn take_deferred(&mut self) -> usize {
        core::mem::take(&mut self.deferred)
    }

    /// Keep the buffer of the payload [`take_deferred`](Self::take_deferred)
    /// returned. It holds exactly that payload.
    pub(super) fn keep(&mut self, buf: Buf) {
        if self.bufs.push_back(buf).is_err() {
            unreachable!("`can_keep` left room for the deferred payload");
        }
    }

    /// Uncount a deferred payload that was copied instead.
    pub(super) fn uncount(&mut self, len: usize) {
        self.len -= len;
    }

    /// Drop the buffers already read. A buffer read by `recv_with` can only go
    /// once the slice it lent out is gone.
    fn trim(&mut self) {
        while let Some(front) = self.bufs.front() {
            if self.read < front.len() {
                break;
            }
            self.bufs.pop_front();
            self.read = 0;
        }
    }

    /// Dequeue into `data`. Returns the octets copied.
    pub(super) fn read_into(&mut self, data: &mut [u8]) -> usize {
        self.trim();
        let mut copied = 0;
        while copied < data.len() {
            let Some(front) = self.bufs.front() else { break };
            let n = (front.len() - self.read).min(data.len() - copied);
            data[copied..copied + n].copy_from_slice(&front[self.read..self.read + n]);
            copied += n;
            self.read += n;
            self.len -= n;
            self.trim();
        }
        copied
    }

    /// Call `f` with the unread part of the front buffer, and dequeue what it
    /// returns. Only for a queue that is not empty.
    pub(super) fn recv_with<'b, R>(&'b mut self, f: impl FnOnce(&'b mut [u8]) -> (usize, R)) -> (usize, R) {
        self.trim();
        let Self { bufs, read, len, .. } = self;
        let front = bufs.front_mut().expect("recv_with on an empty queue");
        let unread = front.len() - *read;
        let (size, result) = f(&mut front[*read..]);
        let size = size.min(unread);
        *read += size;
        *len -= size;
        (size, result)
    }

    /// The unread part of the front buffer, up to `size` octets.
    pub(super) fn peek(&mut self, size: usize) -> &[u8] {
        self.trim();
        match self.bufs.front() {
            Some(front) => &front[self.read..front.len().min(self.read + size)],
            None => &[],
        }
    }

    /// Copy into `data` without dequeuing. Returns the octets copied.
    pub(super) fn peek_into(&self, data: &mut [u8]) -> usize {
        let mut copied = 0;
        let mut skip = self.read;
        for buf in self.bufs.iter() {
            let n = (buf.len() - skip).min(data.len() - copied);
            data[copied..copied + n].copy_from_slice(&buf[skip..skip + n]);
            copied += n;
            skip = 0;
            if copied == data.len() {
                break;
            }
        }
        copied
    }

    /// Drop everything, for a new connection.
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// The octets in the buffers add up to `len`, with the deferred payload.
    /// Called with the socket's other invariants, which only debug builds check.
    pub(super) fn check(&self) {
        let held: usize = self.bufs.iter().map(|b| b.len()).sum();
        assert_eq!(held - self.read + self.deferred, self.len, "zero-copy queue length");
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn payload(octets: &[u8]) -> Buf {
        let mut buf = crate::buffers::test_kept_buf();
        buf.set_len(octets.len());
        buf.copy_from_slice(octets);
        buf
    }

    fn queue(payloads: &[&[u8]]) -> RxQueue {
        let mut q = RxQueue::default();
        for p in payloads {
            q.deferred = 0;
            q.len += p.len();
            q.keep(payload(p));
        }
        q
    }

    #[test]
    fn reads_across_buffers_in_order() {
        let mut q = queue(&[b"abc", b"defg", b"hi"]);
        let mut out = [0; 5];
        assert_eq!(q.peek_into(&mut out), 5);
        assert_eq!(&out, b"abcde");
        assert_eq!(q.read_into(&mut out), 5);
        assert_eq!(&out, b"abcde");
        assert_eq!(q.len(), 4);
        assert_eq!(q.peek(10), b"fg");
        let mut rest = [0; 8];
        assert_eq!(q.read_into(&mut rest), 4);
        assert_eq!(&rest[..4], b"fghi");
        assert!(q.is_empty() && q.bufs.is_empty());
    }

    #[test]
    fn recv_with_keeps_a_lent_buffer_until_the_next_access() {
        let mut q = queue(&[b"abc", b"de"]);
        let (n, seen) = q.recv_with(|s| (s.len(), s.to_vec()));
        assert_eq!((n, &seen[..]), (3, &b"abc"[..]));
        // The read buffer stays until the next access drops it.
        assert_eq!(q.bufs.len(), 2);
        assert_eq!(q.recv_with(|s| (1, s[0])), (1, b'd'));
        assert_eq!(q.bufs.len(), 1);
        assert_eq!(q.len(), 1);
        // `f` may claim more than it was given: only what it was given counts.
        assert_eq!(q.recv_with(|s| (s.len() + 9, ())).0, 1);
        assert!(q.is_empty());
    }

    #[test]
    fn deferred_payload_counts_until_kept_or_uncounted() {
        let mut q = RxQueue::default();
        assert!(!q.can_keep(MIN_KEPT_PAYLOAD - 1));
        q.defer(MIN_KEPT_PAYLOAD);
        assert!(!q.can_keep(MIN_KEPT_PAYLOAD), "one deferred payload at a time");
        assert_eq!(q.len(), MIN_KEPT_PAYLOAD);
        let len = q.take_deferred();
        q.uncount(len);
        assert!(q.is_empty());
        q.check();
    }
}
