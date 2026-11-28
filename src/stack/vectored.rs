//! Synchronous egress for drivers that can consume borrowed payloads.

use super::*;
use crate::driver::PacketMeta;

pub(crate) enum Transport<'a> {
    #[cfg(feature = "tcp")]
    Tcp(&'a crate::tcp::TcpRepr<'a>),
    #[cfg(feature = "udp")]
    Udp {
        src: u16,
        dst: u16,
        data: &'a [u8],
        meta: PacketMeta,
    },
}

/// Link header and address checksum for one routed transport flow. TCP can
/// send a whole window before control returns to the stack's ingress loop.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
pub(crate) struct Prefix {
    #[cfg(feature = "medium-ethernet")]
    ethernet: Option<[u8; ETHERNET_HEADER_LEN]>,
    pseudo_sum: u16,
}

impl TxContext<'_, '_> {
    /// A frame that must be parked, fragmented or logged in full still uses
    /// the ordinary owned buffer path.
    pub(crate) fn vectored_prefix(
        &self,
        route: &EgressRoute,
        src: IpAddr,
        dst: IpAddr,
        protocol: IpProtocol,
    ) -> Option<Prefix> {
        let iface = self.ifaces.get(route.iface.index());
        if !iface.caps.tx_scatter_gather
            || route.is_loopback()
            || iface.caps.tx_headroom != 0
            || cfg!(feature = "packet-log")
        {
            return None;
        }
        #[cfg(feature = "medium-ieee802154")]
        if iface.medium() == Medium::Ieee802154 {
            return None;
        }
        #[cfg(feature = "medium-ethernet")]
        let ethernet = if iface.medium() == Medium::Ethernet {
            if !route.next_hop.is_unicast() || iface.is_broadcast(&dst) {
                return None;
            }
            let NeighborAnswer::Found(HardwareAddress::Ethernet(mac)) =
                self.inner.neighbor_cache.lookup(&(route.iface, route.next_hop))
            else {
                return None;
            };
            let mut bytes = [0; ETHERNET_HEADER_LEN];
            let mut frame = EthernetFrame::new_unchecked(&mut bytes);
            frame.set_src_addr(iface.ethernet_addr());
            frame.set_dst_addr(mac);
            frame.set_ethertype(match dst {
                #[cfg(feature = "ipv4")]
                IpAddr::V4(_) => EthernetProtocol::Ipv4,
                #[cfg(feature = "ipv6")]
                IpAddr::V6(_) => EthernetProtocol::Ipv6,
            });
            Some(bytes)
        } else {
            None
        };
        Some(Prefix {
            #[cfg(feature = "medium-ethernet")]
            ethernet,
            pseudo_sum: checksum::pseudo_header(&src, &dst, protocol, 0),
        })
    }

    pub(crate) fn transmit_vectored(
        &mut self,
        route: &EgressRoute,
        src: IpAddr,
        dst: IpAddr,
        hop_limit: u8,
        transport: Transport<'_>,
    ) -> Option<Result<(), Blocked>> {
        let prefix = route.vectored.as_ref()?;
        let iface = self.ifaces.get_mut(route.iface.index());
        let (protocol, header_len, data, meta) = match transport {
            #[cfg(feature = "tcp")]
            Transport::Tcp(tcp) => (
                IpProtocol::Tcp,
                tcp.header_len(),
                [tcp.payload, tcp.payload2],
                PacketMeta::default(),
            ),
            #[cfg(feature = "udp")]
            Transport::Udp { data, meta, .. } => (IpProtocol::Udp, UDP_HEADER_LEN, [data, &[][..]], meta),
        };
        let ip_len = match dst {
            #[cfg(feature = "ipv4")]
            IpAddr::V4(_) => IPV4_HEADER_LEN,
            #[cfg(feature = "ipv6")]
            IpAddr::V6(_) => IPV6_HEADER_LEN,
        };
        let transport_len = header_len.checked_add(data[0].len())?.checked_add(data[1].len())?;
        if transport_len > route.ip_mtu.saturating_sub(ip_len) {
            return None;
        }

        // Maximum Ethernet, IPv6 and TCP (with options) header lengths.
        let mut headers = [0; 14 + 40 + 60];
        #[cfg(feature = "medium-ethernet")]
        let link_len = match &prefix.ethernet {
            Some(bytes) => {
                headers[..ETHERNET_HEADER_LEN].copy_from_slice(bytes);
                ETHERNET_HEADER_LEN
            }
            None => 0,
        };
        #[cfg(not(feature = "medium-ethernet"))]
        let link_len = 0;
        let ip_end = link_len + ip_len;
        let ip = &mut headers[link_len..ip_end];
        match (src, dst) {
            #[cfg(feature = "ipv4")]
            (IpAddr::V4(src), IpAddr::V4(dst)) => {
                write_ipv4_header(ip, transport_len, src, dst, protocol, hop_limit, &iface.caps.checksum)
            }
            #[cfg(feature = "ipv6")]
            (IpAddr::V6(src), IpAddr::V6(dst)) => write_ipv6_header(ip, transport_len, src, dst, protocol, hop_limit),
            #[allow(unreachable_patterns)]
            _ => return None,
        }
        let end = ip_end + header_len;
        let header = &mut headers[ip_end..end];
        let checksum = |bytes: &[u8]| {
            let mut second = if data[1].is_empty() { 0 } else { checksum::data(data[1]) };
            // An odd first slice leaves the first byte of the second slice
            // in the low half of a network-order word.
            if data[0].len() & 1 != 0 {
                second = second.swap_bytes();
            }
            !checksum::combine(&[
                prefix.pseudo_sum,
                transport_len as u16,
                checksum::data(bytes),
                checksum::data(data[0]),
                second,
            ])
        };
        match transport {
            #[cfg(feature = "tcp")]
            Transport::Tcp(repr) => {
                let mut tcp = TcpPacket::new_unchecked(header);
                repr.emit_header(&mut tcp);
                if !iface.caps.checksum.tcp.tx {
                    tcp.set_checksum(checksum(tcp.as_ref()));
                }
            }
            #[cfg(feature = "udp")]
            Transport::Udp { src, dst, .. } => {
                let mut udp = UdpPacket::new_unchecked(header);
                udp.set_src_port(src);
                udp.set_dst_port(dst);
                udp.set_len(transport_len as u16);
                if !iface.caps.checksum.udp.tx {
                    let sum = checksum(udp.as_ref());
                    udp.set_checksum(if sum == 0 { 0xffff } else { sum });
                }
            }
        }
        Some(if iface.driver.transmit_vectored(&headers[..end], data, meta) {
            Ok(())
        } else {
            Err(Blocked::DeviceBusy)
        })
    }
}
