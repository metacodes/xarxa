//! Reassembly of incoming fragments: IPv4 (feature `ipv4-reassembly`) and
//! IPv6 (feature `ipv6-reassembly`), and 6LoWPAN (feature `sixlowpan-reassembly`).
//!
//! The fragments of one datagram are copied into a `DriverBuf` taken from the
//! pool, at their offsets, and the buffer is handed up the stack whole once the
//! last hole is filled. So a reassembled packet must fit one buffer of the pool,
//! and each datagram being reassembled pins one pool buffer until it completes or
//! expires.

use core::fmt;

use crate::buffers::{Buf, Buffers};
use crate::config::REASSEMBLY_BUFFER_COUNT;
use crate::driver::DriverBuf;
use crate::stack::Stack;
use crate::storage::Assembler;
use crate::time::{Clock, Duration, Instant};
use crate::wire::*;

/// Problem when assembling: something was out of bounds, or no packet buffer is free.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub struct AssemblerError;

impl fmt::Display for AssemblerError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "AssemblerError")
    }
}

impl core::error::Error for AssemblerError {}

/// How long a reassembly has to be in progress before the fragments of another
/// datagram may take its slot, when none is free. Long enough that datagrams
/// whose fragments arrive interleaved don't push each other out, and short
/// next to the reassembly timeout, so that one that never completes doesn't
/// block the others for long.
const REASSEMBLY_MIN_AGE: Duration = Duration::from_secs(1);

/// A fragment of a datagram, for [`PacketAssemblerSet::add`].
#[cfg(any(test, feature = "ipv4-reassembly", feature = "sixlowpan-reassembly"))]
pub(crate) struct Fragment<'a, K> {
    /// The datagram it belongs to.
    pub key: K,
    /// Where its data goes in the datagram.
    pub offset: usize,
    pub data: &'a [u8],
    /// The size of the whole datagram, if the fragment tells.
    pub total_size: Option<usize>,
    /// The largest datagram the packet buffer it is reassembled in can take.
    pub max_size: usize,
    /// Whether a fragment that partly overlaps the data received so far
    /// discards it, and starts the reassembly over (RFC 4944 5.3). Without it,
    /// the fragment is merged in, over what was there (IPv4).
    pub restart_on_overlap: bool,
}

/// Holds different fragments of one packet, used for assembling fragmented packets.
///
/// The fragments are assembled into a buffer, taken from the pool when the
/// first one arrives and handed out whole by [`assemble`](Self::assemble). It
/// waits for the other fragments, so it is a [`Buf`]: it is only taken while
/// the pool has one to spare.
#[derive(Debug)]
pub struct PacketAssembler<K> {
    key: Option<K>,
    buffer: Option<Buf>,

    assembler: Assembler,
    total_size: Option<usize>,
    expires_at: Instant,
    // The offset-zero fragment supplies the per-fragment headers. They are
    // saved in the reassembly buffer's headroom, even if it arrives last.
    #[cfg(feature = "ipv6-reassembly")]
    ipv6: Ipv6Assembly,
}

#[cfg(feature = "ipv6-reassembly")]
#[derive(Debug, Copy, Clone)]
enum Ipv6Assembly {
    MissingFirst,
    First {
        prefix: usize,
        previous: usize,
        header: [u8; 8],
        reply: bool,
    },
    Overlapped,
}

impl<K> PacketAssembler<K> {
    /// Create a new empty buffer for fragments.
    pub const fn new() -> Self {
        Self {
            key: None,
            buffer: None,

            assembler: Assembler::new(),
            total_size: None,
            expires_at: Instant::ZERO,
            #[cfg(feature = "ipv6-reassembly")]
            ipv6: Ipv6Assembly::MissingFirst,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.key = None;
        self.buffer = None;
        self.assembler.clear();
        self.total_size = None;
        self.expires_at = Instant::ZERO;
        #[cfg(feature = "ipv6-reassembly")]
        {
            self.ipv6 = Ipv6Assembly::MissingFirst;
        }
    }

    /// The buffer the fragments are assembled into, taken from the pool on first use.
    fn buffer(&mut self, buffers: &Buffers) -> Result<&mut Buf, AssemblerError> {
        if self.buffer.is_none() {
            self.buffer = Some(buffers.alloc_kept().ok_or(AssemblerError)?);
        }
        // NOTE(unwrap): filled in just above.
        Ok(unwrap!(self.buffer.as_mut()))
    }

    /// Add a fragment into the packet that is being reassembled.
    ///
    /// # Errors
    /// - `AssemblerError`: if the packet can't be completed anymore: the
    ///   fragment disagrees on its total size, or puts data past it, or leaves
    ///   more holes than can be tracked, or no packet buffer is free.
    fn add(
        &mut self,
        buffers: &Buffers,
        offset: usize,
        data: &[u8],
        total_size: Option<usize>,
        restart_on_overlap: bool,
    ) -> Result<(), AssemblerError> {
        let len = data.len();
        let end = offset + len;
        if let Some(total_size) = total_size {
            if self.total_size.is_some_and(|old_size| old_size != total_size) {
                return Err(AssemblerError);
            }
            self.total_size = Some(total_size);
        }
        if let Some(total_size) = self.total_size {
            let data_end = self.assembler.iter_data().last().map_or(0, |(_, data_end)| data_end);
            if end.max(data_end) > total_size {
                return Err(AssemblerError);
            }
        }

        if restart_on_overlap {
            let overlap: usize = self
                .assembler
                .iter_data()
                .map(|(start, data_end)| data_end.min(end).saturating_sub(start.max(offset)))
                .sum();
            if overlap == len {
                // All of it is in already: a duplicate. One cut differently looks
                // the same, and is dropped too.
                return Ok(());
            }
            if overlap != 0 {
                debug!("frag assembler: overlapping fragment, starting over");
                self.assembler.clear();
            }
        }

        let buffer = self.buffer(buffers)?;
        if buffer.len() + buffer.tailroom() < end {
            return Err(AssemblerError);
        }

        self.assembler.add(offset, len).map_err(|_| AssemblerError)?;

        // NOTE(unwrap): allocated just above.
        let buffer = unwrap!(self.buffer.as_mut());
        if buffer.len() < end {
            buffer.set_len(end);
        }
        buffer[offset..][..len].copy_from_slice(data);

        debug!("frag assembler: receiving {} octets at offset {}", len, offset);

        Ok(())
    }

    /// Get the reassembled packet, if reassembly is complete.
    /// This will mark the assembler as empty, so that it can be reused.
    fn assemble(&mut self, buffers: &Buffers) -> Option<DriverBuf> {
        if !self.is_complete() {
            return None;
        }

        // NOTE: we can unwrap because `is_complete` already checks this.
        let total_size = self.total_size.unwrap();
        self.buffer(buffers).ok()?.set_len(total_size);
        let buffer = self.buffer.take();
        self.reset();
        buffer.map(Buf::into_driver_buf)
    }

    /// Returns `true` when all fragments have been received, otherwise `false`.
    fn is_complete(&self) -> bool {
        self.total_size == Some(self.assembler.peek_front())
    }

    /// Returns `true` when the packet assembler is free to use.
    fn is_free(&self) -> bool {
        self.key.is_none()
    }
}

/// Set holding multiple [`PacketAssembler`].
#[derive(Debug)]
pub struct PacketAssemblerSet<K: Eq + Copy> {
    assemblers: [PacketAssembler<K>; REASSEMBLY_BUFFER_COUNT],
    /// The datagram reassembled last. A late duplicate of one of its fragments
    /// would start a reassembly that can't complete, so it is dropped.
    #[cfg(any(test, feature = "ipv4-reassembly", feature = "sixlowpan-reassembly"))]
    last_completed: Option<K>,
}

impl<K: Eq + Copy> PacketAssemblerSet<K> {
    /// Create a new set of packet assemblers.
    pub fn new() -> Self {
        Self {
            assemblers: [const { PacketAssembler::new() }; REASSEMBLY_BUFFER_COUNT],
            #[cfg(any(test, feature = "ipv4-reassembly", feature = "sixlowpan-reassembly"))]
            last_completed: None,
        }
    }

    /// Add a fragment to the datagram it belongs to, at `now`. The datagram's
    /// first fragment takes a slot for it, which `timeout` later expires.
    ///
    /// Returns the whole datagram, in a buffer from `buffers`, once its last
    /// fragment is in. A fragment that makes its datagram impossible to
    /// complete is dropped, along with the datagram's slot, if it has one.
    #[cfg(any(test, feature = "ipv4-reassembly", feature = "sixlowpan-reassembly"))]
    pub(crate) fn add(
        &mut self,
        buffers: &Buffers,
        frag: Fragment<'_, K>,
        now: Instant,
        timeout: Duration,
    ) -> Option<DriverBuf> {
        let end = frag.offset + frag.data.len();
        if end > frag.max_size || frag.total_size.is_some_and(|total_size| total_size > frag.max_size) {
            debug!("fragmented packet too large for a packet buffer");
            if let Some(slot) = self.assemblers.iter_mut().find(|slot| slot.key == Some(frag.key)) {
                slot.reset();
            }
            return None;
        }
        if self.last_completed == Some(frag.key) {
            debug!("fragment of a packet already reassembled");
            return None;
        }

        let Some(slot) = self.slot(frag.key, now, timeout) else {
            debug!("No available packet assembler for fragmented packet");
            return None;
        };
        if let Err(e) = slot.add(
            buffers,
            frag.offset,
            frag.data,
            frag.total_size,
            frag.restart_on_overlap,
        ) {
            debug!("fragmentation error: {:?}", e);
            slot.reset();
            return None;
        }
        let packet = slot.assemble(buffers)?;
        self.last_completed = Some(frag.key);
        Some(packet)
    }

    /// The slot of the datagram `key`. A new datagram takes a free slot, or else
    /// the one closest to expiring, once that one is `REASSEMBLY_MIN_AGE` old.
    fn slot(&mut self, key: K, now: Instant, timeout: Duration) -> Option<&mut PacketAssembler<K>> {
        if let Some(i) = self.assemblers.iter().position(|slot| slot.key == Some(key)) {
            return Some(&mut self.assemblers[i]);
        }

        let i = match self.assemblers.iter().position(|slot| slot.is_free()) {
            Some(i) => i,
            None => {
                let mut oldest: Option<usize> = None;
                for (i, slot) in self.assemblers.iter().enumerate() {
                    #[cfg(feature = "ipv6-reassembly")]
                    if matches!(slot.ipv6, Ipv6Assembly::Overlapped) && now < slot.expires_at {
                        continue;
                    }
                    if oldest.is_none_or(|oldest| slot.expires_at < self.assemblers[oldest].expires_at) {
                        oldest = Some(i);
                    }
                }
                let oldest = oldest?;
                // Taken at `expires_at - timeout`, with the timeout set now.
                if now + timeout.saturating_sub(REASSEMBLY_MIN_AGE) < self.assemblers[oldest].expires_at {
                    return None;
                }
                debug!("frag assembler: dropping an incomplete packet for a new one");
                oldest
            }
        };

        let slot = &mut self.assemblers[i];
        slot.reset();
        slot.key = Some(key);
        slot.expires_at = now + timeout;
        Some(slot)
    }

    /// Remove all [`PacketAssembler`]s that are expired.
    pub fn remove_expired(&mut self, clock: &mut Clock) {
        for frag in &mut self.assemblers {
            if !frag.is_free() && clock.expired(frag.expires_at) {
                frag.reset();
            }
        }
    }
}

/// The fields that identify the fragments of one IPv4 datagram.
#[cfg(feature = "ipv4-reassembly")]
#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(crate) struct Ipv4FragKey {
    id: u16,
    src_addr: Ipv4Addr,
    dst_addr: Ipv4Addr,
    protocol: IpProtocol,
}

#[cfg(feature = "ipv4-reassembly")]
impl Ipv4FragKey {
    /// The key identifying the packet a fragment belongs to.
    pub(crate) fn of(packet: &Ipv4Packet<'_>) -> Self {
        Self {
            id: packet.ident(),
            src_addr: packet.src_addr(),
            dst_addr: packet.dst_addr(),
            protocol: packet.next_header(),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Ord, PartialOrd, Clone, Copy)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(crate) enum FragKey {
    #[cfg(feature = "ipv6-reassembly")]
    Ipv6(crate::iface::IfaceHandle, Ipv6Addr, Ipv6Addr, u32),
    #[cfg(feature = "ipv4-reassembly")]
    Ipv4(Ipv4FragKey),
    #[cfg(feature = "sixlowpan-reassembly")]
    Sixlowpan(SixlowpanFragKey),
}

pub(crate) struct FragmentsBuffer {
    pub assembler: PacketAssemblerSet<FragKey>,

    pub reassembly_timeout: Duration,
}

impl FragmentsBuffer {
    pub(crate) fn new() -> Self {
        Self {
            assembler: PacketAssemblerSet::new(),
            reassembly_timeout: Duration::from_secs(60),
        }
    }
}

impl Stack<'_> {
    /// Get the packet reassembly timeout.
    ///
    /// This is how long the fragments of an incoming IP or 6LoWPAN packet are
    /// kept while waiting for the rest of it. The default is 60 seconds.
    pub fn reassembly_timeout(&self) -> Duration {
        self.fragments.reassembly_timeout
    }

    /// Set the packet reassembly timeout.
    ///
    /// Fragments of an incoming IP or 6LoWPAN packet that is not complete by
    /// then are dropped, and the packet buffer they were kept in is freed.
    pub fn set_reassembly_timeout(&mut self, timeout: Duration) {
        self.fragments.reassembly_timeout = timeout;
    }

    #[cfg(feature = "ipv6-reassembly")]
    pub(crate) fn clear_ipv6_fragments(fragments: &mut FragmentsBuffer, iface: crate::iface::IfaceHandle) {
        for slot in &mut fragments.assembler.assemblers {
            if matches!(slot.key, Some(FragKey::Ipv6(handle, ..)) if handle == iface) {
                slot.reset();
            }
        }
    }

    /// Quote the first fragment on timeout, using the same buffer that held
    /// the partial datagram. Overlaps and multicast receive no error.
    #[cfg(feature = "ipv6-reassembly")]
    pub(crate) fn expire_ipv6_fragments(&mut self, clock: &mut Clock) {
        use crate::stack::{DstKind, IngressInfo, LinkDst};
        for i in 0..self.fragments.assembler.assemblers.len() {
            let slot = &mut self.fragments.assembler.assemblers[i];
            let Some(FragKey::Ipv6(iface, ..)) = slot.key else {
                continue;
            };
            if !clock.expired(slot.expires_at) {
                continue;
            }
            let first = slot.ipv6;
            let buffer = slot.buffer.take();
            slot.reset();
            if let (
                Ipv6Assembly::First {
                    prefix,
                    header,
                    reply: true,
                    ..
                },
                Some(mut buf),
            ) = (first, buffer)
            {
                buf.push_front(prefix);
                let len = IPV6_HEADER_LEN + usize::from(u16::from_be_bytes([buf[4], buf[5]]));
                buf.set_len(len);
                buf.copy_within(prefix..len - 8, prefix + 8);
                buf[prefix..prefix + 8].copy_from_slice(&header);
                let info = IngressInfo {
                    iface,
                    dst: DstKind::Unicast,
                    link_dst: LinkDst::Unicast,
                };
                self.transmit_icmpv6_error(
                    info,
                    buf.into_driver_buf(),
                    Icmpv6Message::TimeExceeded,
                    Icmpv6TimeExceeded::FragReassemExceeded.into(),
                    0,
                    false,
                );
            }
        }
    }

    /// Remove an atomic fragment header, or assemble a fragmented datagram.
    /// Called after the IPv6 source and destination have passed ingress checks.
    #[cfg(feature = "ipv6-reassembly")]
    pub(crate) fn reassemble_ipv6(
        &mut self,
        info: crate::stack::IngressInfo,
        mut buf: DriverBuf,
        pos: crate::ipv6_frag::Position,
        now: Instant,
    ) -> Option<DriverBuf> {
        let head = pos.start + crate::ipv6_frag::HEADER_LEN;
        let header: [u8; 8] = buf.get(pos.start..head)?.try_into().ok()?;
        let next = IpProtocol(header[0]);
        let bits = u16::from_be_bytes([header[2], header[3]]);
        let offset = usize::from(bits & !7);
        let more = bits & 1 != 0;
        let id = u32::from_be_bytes(header[4..8].try_into().ok()?);
        use crate::ipv6_frag::FirstHeader;
        let first = if offset == 0 {
            crate::ipv6_frag::first_header(next, &buf[head..])
        } else {
            FirstHeader::Complete
        };
        if first == FirstHeader::NeighborDiscovery {
            return None;
        }
        if first == FirstHeader::Incomplete {
            self.transmit_icmpv6_error(
                info,
                buf,
                Icmpv6Message::ParamProblem,
                Icmpv6ParamProblem::IncompleteHeaderChain.into(),
                0,
                false,
            );
            return None;
        }
        if offset == 0 && !more {
            // RFC 6946: atomic fragments never touch a reassembly queue.
            buf.copy_within(head.., pos.start);
            let len = buf.len() - crate::ipv6_frag::HEADER_LEN;
            buf.set_len(len);
            buf[pos.previous] = next.0;
            buf[4..6].copy_from_slice(&((len - IPV6_HEADER_LEN) as u16).to_be_bytes());
            return Some(buf);
        }

        let len = buf.len() - head;
        let end = offset + len;
        if more && !len.is_multiple_of(8) || end + pos.start - IPV6_HEADER_LEN > u16::MAX as usize {
            if first != FirstHeader::IcmpError && (offset == 0 || next != IpProtocol::Icmpv6) {
                let pointer = if more && !len.is_multiple_of(8) {
                    4
                } else {
                    (pos.start + 2) as u32
                };
                self.transmit_icmpv6_error(
                    info,
                    buf,
                    Icmpv6Message::ParamProblem,
                    Icmpv6ParamProblem::ErroneousHdrField.into(),
                    pointer,
                    false,
                );
            }
            return None;
        }
        if len == 0 {
            return None;
        }
        let ip = Ipv6Packet::new_unchecked(&mut buf);
        let key = FragKey::Ipv6(info.iface, ip.src_addr(), ip.dst_addr(), id);
        let set = &mut self.fragments.assembler;
        let timeout = self.fragments.reassembly_timeout.min(Duration::from_secs(60));
        let slot = set.slot(key, now, timeout)?;
        // Keep an overlapped datagram's key until timeout, but release its
        // buffer immediately. Further fragments cannot revive it (RFC 5722).
        if matches!(slot.ipv6, Ipv6Assembly::Overlapped) {
            return None;
        }
        if slot
            .assembler
            .iter_data()
            .any(|(left, right)| left < end && offset < right)
        {
            slot.ipv6 = Ipv6Assembly::Overlapped;
            slot.buffer = None;
            return None;
        }
        if offset == 0 {
            let Ok(out) = slot.buffer(&self.inner.buffers) else {
                slot.reset();
                return None;
            };
            if !out.ensure_headroom(pos.start) {
                slot.reset();
                return None;
            }
            out.push_front(pos.start);
            out[..pos.start].copy_from_slice(&buf[..pos.start]);
            out.pull_front(pos.start);
            out.set_meta(buf.meta());
            slot.ipv6 = Ipv6Assembly::First {
                prefix: pos.start,
                previous: pos.previous,
                header,
                reply: info.is_unicast() && first == FirstHeader::Complete,
            };
        }
        let first = slot.ipv6;
        let prefix = match first {
            Ipv6Assembly::First { prefix, .. } => prefix,
            _ => 0,
        };
        let datagram_end = end.max(slot.assembler.iter_data().last().map_or(0, |(_, right)| right));
        if datagram_end > self.inner.buf_capacity.saturating_sub(prefix)
            || datagram_end + prefix.saturating_sub(IPV6_HEADER_LEN) > u16::MAX as usize
        {
            slot.reset();
            return None;
        }
        if slot
            .add(&self.inner.buffers, offset, &buf[head..], (!more).then_some(end), false)
            .is_err()
        {
            slot.reset();
            return None;
        }
        let mut packet = slot.assemble(&self.inner.buffers)?;
        packet.push_front(prefix);
        let Ipv6Assembly::First { previous, header, .. } = first else {
            return None;
        };
        packet[previous] = header[0];
        let len = packet.len() - IPV6_HEADER_LEN;
        packet[4..6].copy_from_slice(&(len as u16).to_be_bytes());
        Some(packet)
    }

    /// Add an IPv4 fragment to the packet it belongs to.
    ///
    /// Returns the whole packet once its last fragment is in, with this
    /// fragment's IP header in front, patched to describe the whole datagram.
    /// `None` while the packet is incomplete, or if the fragment was dropped.
    #[cfg(feature = "ipv4-reassembly")]
    pub(crate) fn reassemble_ipv4(&mut self, mut buf: DriverBuf, now: Instant) -> Option<DriverBuf> {
        let ipv4_packet = Ipv4Packet::new_unchecked(&mut buf);
        let header_len = ipv4_packet.header_len() as usize;
        let offset = ipv4_packet.frag_offset() as usize;
        let data = ipv4_packet.payload();
        let frag = Fragment {
            key: FragKey::Ipv4(Ipv4FragKey::of(&ipv4_packet)),
            offset,
            data,
            // The last fragment tells the size of the whole datagram.
            total_size: (!ipv4_packet.more_frags()).then_some(offset + data.len()),
            // The reassembled packet gets an IP header in front.
            max_size: self.inner.buf_capacity - header_len,
            restart_on_overlap: false,
        };
        let mut payload =
            self.fragments
                .assembler
                .add(&self.inner.buffers, frag, now, self.fragments.reassembly_timeout)?;

        // The reassembled packet is this fragment's IP header, patched to
        // describe the whole datagram, in front of the reassembled payload.
        let payload_len = payload.len();
        if !payload.ensure_headroom(header_len) {
            debug!("reassembled packet does not fit in a packet buffer");
            return None;
        }
        payload.push_front(header_len);
        payload[..header_len].copy_from_slice(&buf[..header_len]);
        let mut packet = Ipv4Packet::new_unchecked(&mut payload);
        packet.set_total_len((header_len + payload_len) as u16);
        packet.set_more_frags(false);
        packet.set_frag_offset(0);
        // Always computed, whatever the device offloads: the reassembled packet
        // continues up the ingress path and is handed to raw sockets as-is, so its
        // header has to describe itself correctly.
        packet.fill_checksum();
        Some(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::idle_deadline;

    #[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Debug)]
    struct Key {
        id: usize,
    }

    const TIMEOUT: Duration = Duration::from_secs(60);

    /// A fragment of datagram `id`, merged over what was there on overlap.
    fn frag(id: usize, offset: usize, data: &[u8], total_size: Option<usize>) -> Fragment<'_, Key> {
        Fragment {
            key: Key { id },
            offset,
            data,
            total_size,
            max_size: crate::buffers::TEST_POOL_SIZE,
            restart_on_overlap: false,
        }
    }

    fn add(set: &mut PacketAssemblerSet<Key>, now: Instant, frag: Fragment<Key>) -> Option<std::vec::Vec<u8>> {
        set.add(crate::buffers::test_buffers(), frag, now, TIMEOUT)
            .map(|buf| buf.to_vec())
    }

    #[test]
    fn packet_assembler_overlap() {
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, b"Rust", Some(5))), None);
        assert_eq!(
            add(&mut set, Instant::ZERO, frag(0, 1, b"Rust", Some(5))).as_deref(),
            Some(&b"RRust"[..])
        );
    }

    #[test]
    fn packet_assembler_assemble() {
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, b"Hello ", None)), None);
        assert_eq!(
            add(&mut set, Instant::ZERO, frag(0, 6, b"World!", Some(12))).as_deref(),
            Some(&b"Hello World!"[..])
        );
    }

    #[test]
    fn packet_assembler_out_of_order_assemble() {
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 6, b"World!", Some(12))), None);
        assert_eq!(
            add(&mut set, Instant::ZERO, frag(0, 0, b"Hello ", None)).as_deref(),
            Some(&b"Hello World!"[..])
        );
    }

    /// The fragments of a datagram larger than a packet buffer are dropped
    /// without taking a slot, and free the one the datagram had.
    #[test]
    fn packet_assembler_too_large() {
        let size = crate::buffers::TEST_POOL_SIZE;
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, &[0; 8], Some(size + 1))), None);
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, size - 7, &[0; 8], None)), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, &[0; 8], None)), None);
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 16, &[0; 8], Some(size + 1))), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
        assert_eq!(
            add(&mut set, Instant::ZERO, frag(1, 0, &[1; 8], Some(8))).as_deref(),
            Some(&[1; 8][..])
        );
    }

    /// A fragment that makes its datagram impossible to complete frees the slot.
    #[test]
    fn packet_assembler_error_frees_slot() {
        let mut set = PacketAssemblerSet::new();
        // Data past the total size, in either order.
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, b"ab", None)), None);
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 2, b"cdef", Some(4))), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
        assert_eq!(add(&mut set, Instant::ZERO, frag(1, 4, b"ef", None)), None);
        assert_eq!(add(&mut set, Instant::ZERO, frag(1, 0, b"ab", Some(2))), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
        // Two different total sizes.
        assert_eq!(add(&mut set, Instant::ZERO, frag(2, 0, b"ab", Some(4))), None);
        assert_eq!(add(&mut set, Instant::ZERO, frag(2, 2, b"cd", Some(6))), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
    }

    /// A late duplicate of a fragment of the datagram just completed doesn't
    /// start a reassembly that could never complete.
    #[test]
    fn packet_assembler_late_duplicate() {
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 0, b"ab", None)), None);
        assert!(add(&mut set, Instant::ZERO, frag(0, 2, b"cd", Some(4))).is_some());
        assert_eq!(add(&mut set, Instant::ZERO, frag(0, 2, b"cd", Some(4))), None);
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
    }

    /// With every slot taken, a new datagram takes the place of the one closest
    /// to expiring, once that one has had `REASSEMBLY_MIN_AGE`.
    #[test]
    fn packet_assembler_eviction() {
        let mut set = PacketAssemblerSet::new();
        for id in 0..REASSEMBLY_BUFFER_COUNT {
            assert_eq!(
                add(&mut set, Instant::from_millis(id as u32), frag(id, 0, b"ab", None)),
                None
            );
        }
        let new = REASSEMBLY_BUFFER_COUNT;
        assert_eq!(
            add(&mut set, Instant::from_millis(999), frag(new, 0, b"ab", Some(2))),
            None
        );
        assert!(set.assemblers.iter().all(|slot| slot.key != Some(Key { id: new })));
        assert_eq!(
            add(&mut set, Instant::from_millis(1000), frag(new, 0, b"ab", Some(2))).as_deref(),
            Some(&b"ab"[..])
        );
        // The oldest one was dropped, the others are still there.
        assert!(set.assemblers.iter().all(|slot| slot.key != Some(Key { id: 0 })));
        for id in (0..REASSEMBLY_BUFFER_COUNT).skip(1) {
            assert!(set.assemblers.iter().any(|slot| slot.key == Some(Key { id })));
        }
    }

    /// With `restart_on_overlap` (6LoWPAN), a fragment that overlaps the data so
    /// far, other than as a duplicate, starts the reassembly over.
    #[test]
    fn packet_assembler_restart_on_overlap() {
        let restart = |offset, data, total_size| Fragment {
            restart_on_overlap: true,
            ..frag(0, offset, data, total_size)
        };
        let mut set = PacketAssemblerSet::new();
        assert_eq!(add(&mut set, Instant::ZERO, restart(0, b"abcd", Some(8))), None);
        // A duplicate is dropped.
        assert_eq!(add(&mut set, Instant::ZERO, restart(2, b"XX", Some(8))), None);
        // One that overlaps differently discards "abcd".
        assert_eq!(add(&mut set, Instant::ZERO, restart(2, b"cdef", Some(8))), None);
        assert_eq!(add(&mut set, Instant::ZERO, restart(6, b"gh", Some(8))), None);
        assert_eq!(
            add(&mut set, Instant::ZERO, restart(0, b"AB", Some(8))).as_deref(),
            Some(&b"ABcdefgh"[..])
        );
    }

    #[test]
    fn packet_assembler_set_full() {
        let mut set = PacketAssemblerSet::new();
        for id in 0..REASSEMBLY_BUFFER_COUNT {
            assert_eq!(add(&mut set, Instant::ZERO, frag(id, 0, b"ab", None)), None);
        }
        let new = REASSEMBLY_BUFFER_COUNT;
        assert_eq!(add(&mut set, Instant::ZERO, frag(new, 0, b"ab", Some(2))), None);
        assert!(set.assemblers.iter().all(|slot| slot.key != Some(Key { id: new })));
    }

    #[test]
    fn packet_assembler_set_expiry() {
        let mut set = PacketAssemblerSet::new();
        assert_eq!(
            set.add(
                crate::buffers::test_buffers(),
                frag(0, 0, b"ab", None),
                Instant::ZERO,
                Duration::from_secs(10)
            )
            .map(|buf| buf.len()),
            None
        );
        let mut clock = Clock::new(Instant::from_secs(9));
        set.remove_expired(&mut clock);
        assert_eq!(clock.next(), Instant::from_secs(10));

        // Polling at the deadline removes it.
        let mut clock = Clock::new(Instant::from_secs(10));
        set.remove_expired(&mut clock);
        assert_eq!(clock.next(), idle_deadline(clock.now()));
        assert!(set.assemblers.iter().all(|slot| slot.is_free()));
    }
}
