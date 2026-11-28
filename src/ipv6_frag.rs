//! Locate the IPv6 Fragment header without reconstructing the extension headers.
// IEEE 802.15.4 fragments the compressed datagram at the adaptation layer.
#![cfg_attr(
    not(any(feature = "ipv6-reassembly", feature = "medium-ip", feature = "medium-ethernet")),
    allow(dead_code)
)]

#[cfg(feature = "ipv6-fragmentation")]
use crate::error::Malformed;
#[cfg(feature = "ipv6-fragmentation")]
use crate::wire::IPV6_HEADER_LEN;
use crate::wire::{IpProtocol, Ipv6ExtHeader};

pub(crate) const HEADER_LEN: usize = 8;

/// Offset of a header and of the Next Header field that names it.
#[derive(Clone, Copy)]
pub(crate) struct Position {
    pub start: usize,
    pub previous: usize,
}

#[cfg(feature = "ipv6-fragmentation")]
impl Position {
    const FIRST: Self = Self {
        start: IPV6_HEADER_LEN,
        previous: 6,
    };

    fn advance(self, bytes: &[u8]) -> Result<Self, Malformed> {
        let ext = Ipv6ExtHeader::new_checked(&bytes[self.start..])?;
        Ok(Self {
            start: self.start + ext.header_len(),
            previous: self.start,
        })
    }
}

/// RFC 8200 section 4.5: hop-by-hop options and all headers through the
/// routing header are repeated in every fragment. Final-destination options
/// belong to the fragmentable part.
#[cfg(feature = "ipv6-fragmentation")]
pub(crate) fn split(bytes: &[u8]) -> Result<Position, Malformed> {
    let mut pos = Position::FIRST;
    let mut split = pos;
    loop {
        match IpProtocol(bytes[pos.previous]) {
            IpProtocol::HopByHop if pos.start == IPV6_HEADER_LEN => {
                pos = pos.advance(bytes)?;
                split = pos;
            }
            IpProtocol::Ipv6Route => {
                pos = pos.advance(bytes)?;
                split = pos;
            }
            IpProtocol::Ipv6Opts => pos = pos.advance(bytes)?,
            IpProtocol::Ipv6Frag | IpProtocol::HopByHop => return Err(Malformed),
            _ => return Ok(split),
        }
    }
}

/// Information available from the first fragment's header chain.
#[derive(PartialEq, Eq)]
pub(crate) enum FirstHeader {
    Complete,
    IcmpError,
    NeighborDiscovery,
    Incomplete,
}

pub(crate) fn first_header(mut next: IpProtocol, mut data: &[u8]) -> FirstHeader {
    use FirstHeader::*;
    while next == IpProtocol::Ipv6Opts {
        let Ok(ext) = Ipv6ExtHeader::new_checked(data) else {
            return Incomplete;
        };
        next = ext.next_header();
        data = &data[ext.header_len()..];
    }
    match next {
        IpProtocol::HopByHop | IpProtocol::Ipv6Route | IpProtocol::Ipv6Frag => Incomplete,
        IpProtocol::Udp if data.len() < 8 => Incomplete,
        IpProtocol::Tcp
            if !data.get(12).is_some_and(|n| {
                let len = usize::from(n >> 4) * 4;
                len >= 20 && len <= data.len()
            }) =>
        {
            Incomplete
        }
        IpProtocol::Icmpv6 => match data.first() {
            Some(133..=137 | 148 | 149) => NeighborDiscovery,
            Some(0..=127) => IcmpError,
            _ if data.len() < 8 => Incomplete,
            _ => Complete,
        },
        _ => Complete,
    }
}
