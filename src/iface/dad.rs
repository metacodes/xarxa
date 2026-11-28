//! Duplicate address detection (RFC 4862 section 5.4).

use super::*;
#[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
use crate::time::Duration;

/// Whether the interface may use a configured address.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressState {
    /// The address is available to the stack.
    Assigned,
    /// The address is waiting for duplicate address detection.
    Tentative,
    /// Another node claimed this address on the same link.
    Duplicate,
}

// Probe one address at a time so the timer and nonce cost is per interface.
#[derive(Default)]
pub(crate) struct Dad {
    pub(crate) enabled: bool,
    probe: Option<Probe>,
}

#[derive(Clone, Copy)]
struct Probe {
    target: Ipv6Addr,
    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    deadline: Instant,
    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    nonce: Option<[u8; 6]>,
}

impl Dad {
    pub(super) fn retain_probe(&mut self, addrs: &[IfaceAddr]) {
        if let Some(p) = self.probe
            && !addrs
                .iter()
                .any(|a| a.cidr.address() == IpAddr::V6(p.target) && a.state == AddressState::Tentative)
        {
            self.probe = None;
        }
    }

    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    pub(crate) fn own_probe(&self, addr: Ipv6Addr, nonce: &[u8]) -> bool {
        self.probe
            .is_some_and(|p| p.target == addr && p.nonce.as_ref().is_some_and(|sent| sent == nonce))
    }
}

impl Iface<'_, '_> {
    /// Enable duplicate address detection on this interface. Disabled by default.
    ///
    /// Enabling it puts the interface's IPv6 addresses through DAD, including the
    /// link-local address. A tentative or duplicate address cannot be used by sockets.
    /// Bare-IP interfaces do not perform neighbor discovery.
    pub fn set_dad_enabled(&mut self, enabled: bool) {
        let iface = self.state_mut();
        if iface.has_link_layer() && iface.dad.enabled != enabled {
            iface.dad.enabled = enabled;
            iface.reset_dad();
            self.invalidate();
        }
    }

    /// Whether duplicate address detection is enabled on this interface.
    pub fn dad_enabled(&self) -> bool {
        self.state().dad.enabled
    }
}

impl IfaceState<'_> {
    pub(crate) fn reset_dad(&mut self) {
        self.dad.probe = None;
        for a in self.ip_addrs.iter_mut() {
            if matches!(a.cidr, IpCidr::V6(_)) {
                a.state = if self.dad.enabled {
                    AddressState::Tentative
                } else {
                    AddressState::Assigned
                };
            }
        }
    }

    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    pub(crate) fn dad_conflict(&mut self, target: Ipv6Addr) -> bool {
        if let Some(a) = self
            .ip_addrs
            .iter_mut()
            .find(|a| a.cidr.address() == IpAddr::V6(target))
            && a.state == AddressState::Tentative
        {
            a.state = AddressState::Duplicate;
            self.config_changed();
            return true;
        }
        false
    }

    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    pub(crate) fn dad_poll(&mut self, inner: &mut StackInner, clock: &mut Clock) {
        if !self.dad.enabled || !self.link_up() {
            return;
        }
        let Some(p) = self.dad.probe else {
            if let Some(target) = self.ip_addrs.iter().find_map(|a| match a.cidr {
                IpCidr::V6(cidr) if a.state == AddressState::Tentative => Some(cidr.address()),
                _ => None,
            }) {
                let delay = Duration::from_millis(1 + inner.rand.rand_u32() % 1000);
                self.dad.probe = Some(Probe {
                    target,
                    deadline: clock.now() + delay,
                    nonce: None,
                });
                clock.after(delay);
            }
            return;
        };
        if !clock.expired(p.deadline) {
            return;
        }
        if p.nonce.is_some() {
            if let Some(a) = self
                .ip_addrs
                .iter_mut()
                .find(|a| a.cidr.address() == IpAddr::V6(p.target))
            {
                a.state = AddressState::Assigned;
            }
            self.dad.probe = None;
            self.config_changed();
            clock.poll_again();
            return;
        }

        if let Err(blocked) = self.can_transmit_new_packet() {
            blocked.schedule_retry(clock);
            return;
        }
        let mut buf = match inner.alloc_obligation(&mut *self.driver) {
            Ok(buf) => buf,
            Err(blocked) => {
                blocked.schedule_retry(clock);
                return;
            }
        };
        // RFC 7527: a reflected probe carries our nonce. A peer probing for
        // the same address, even with the same hardware address, carries its own.
        let mut nonce = [0; 6];
        nonce[..4].copy_from_slice(&inner.rand.rand_u32().to_be_bytes());
        nonce[4..].copy_from_slice(&inner.rand.rand_u16().to_be_bytes());
        let src = Ipv6Addr::UNSPECIFIED;
        let dst = p.target.solicited_node();
        buf.reserve(self.ip_headroom + IPV6_HEADER_LEN);
        buf.set_len(32);
        let mut ns = Icmpv6Packet::new_unchecked(&mut buf);
        ns.set_msg_type(Icmpv6Message::NeighborSolicit);
        ns.set_msg_code(0);
        ns.clear_reserved();
        ns.set_target_addr(p.target);
        let option = ns.payload_mut();
        option[0] = NdiscOptionType::Nonce.into();
        option[1] = 1;
        option[2..].copy_from_slice(&nonce);
        if self.checksum_caps().icmpv6.tx {
            ns.set_checksum(0);
        } else {
            ns.fill_checksum(&src, &dst);
        }
        crate::stack::push_ipv6_header(&mut buf, src, dst, IpProtocol::Icmpv6, 255);
        if let Err((blocked, _)) = inner.transmit_ip(self, dst.into(), dst.into(), buf, EthernetProtocol::Ipv6) {
            blocked.schedule_retry(clock);
            return;
        }
        let wait = Duration::from_secs(1);
        self.dad.probe = Some(Probe {
            deadline: clock.now() + wait,
            nonce: Some(nonce),
            ..p
        });
        clock.after(wait);
    }
}
