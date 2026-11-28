//! The original 10-byte virtio_net_hdr used by Linux TUN/TAP.
use crate::wire::*;

pub(super) const LEN: usize = 10;

/// Prepare the partial TCP checksum Linux requires for GSO. The IPv4 header
/// must already be valid when the packet enters the host's receive path.
pub(super) fn tcp_header(frame: &mut [u8], link_len: usize, mss: u16) -> Option<[u8; LEN]> {
    let ip = frame.get_mut(link_len..)?;
    let (kind, ip_len, seed) = match IpVersion::of_packet(ip).ok()? {
        #[cfg(feature = "ipv4")]
        IpVersion::V4 => {
            let packet = Ipv4Packet::new_checked(ip).ok()?;
            if packet.next_header() != IpProtocol::Tcp {
                return None;
            }
            let seed = checksum::pseudo_header_v4(
                &packet.src_addr(),
                &packet.dst_addr(),
                IpProtocol::Tcp,
                packet.payload().len() as u32,
            );
            (1, usize::from(packet.header_len()), seed)
        }
        #[cfg(feature = "ipv6")]
        IpVersion::V6 => {
            let packet = Ipv6Packet::new_checked(ip).ok()?;
            if packet.next_header() != IpProtocol::Tcp {
                return None;
            }
            let seed = checksum::pseudo_header_v6(
                &packet.src_addr(),
                &packet.dst_addr(),
                IpProtocol::Tcp,
                packet.payload().len() as u32,
            );
            (4, IPV6_HEADER_LEN, seed)
        }
    };
    let mut tcp = TcpPacket::new_checked(&mut ip[ip_len..]).ok()?;
    tcp.set_checksum(seed);
    let tcp_len = u16::from(tcp.header_len());
    #[cfg(feature = "ipv4")]
    if kind == 1 {
        Ipv4Packet::new_unchecked(ip).fill_checksum();
    }
    let start = (link_len + ip_len) as u16;
    let mut header = [0; LEN];
    header[0] = 1; // VIRTIO_NET_HDR_F_NEEDS_CSUM
    header[1] = kind;
    header[2..4].copy_from_slice(&(start + tcp_len).to_ne_bytes());
    header[4..6].copy_from_slice(&mss.to_ne_bytes());
    header[6..8].copy_from_slice(&start.to_ne_bytes());
    header[8..10].copy_from_slice(&16u16.to_ne_bytes());
    Some(header)
}

/// Retryable superpackets have zero checksum fields on the driver boundary.
pub(super) fn clear_checksums(frame: &mut [u8], link_len: usize, header: [u8; LEN]) {
    if header[1] == 1 {
        frame[link_len + 10..link_len + 12].fill(0);
    }
    let tcp = usize::from(u16::from_ne_bytes([header[6], header[7]]));
    frame[tcp + 16..tcp + 18].fill(0);
}
