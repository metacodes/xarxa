#![cfg(all(feature = "medium-ip", feature = "ipv4", feature = "udp"))]

#[path = "../src/test_device.rs"]
mod test_device;

use core::num::NonZeroUsize;
use test_device::TestDevice;
use xarxa::iface::Medium;
use xarxa::time::Instant;
use xarxa::wire::{HardwareAddress, IpAddr, IpCidr, SocketAddr};
use xarxa::{Stack, StaticPool};

#[test]
fn budget_applies_to_each_interface_and_reschedules_only_after_a_full_burst() {
    let mut stack = Stack::new(Box::leak(Box::new(StaticPool::<1500, 16>::new())), 11);
    let socket = stack.add_udp_socket().unwrap();
    stack.udp_socket(socket).bind(1000, SocketAddr::UNSPECIFIED).unwrap();
    let devices = [1, 2].map(|subnet| {
        let local = IpAddr::v4(192, 0, subnet, 1);
        let remote = IpAddr::v4(192, 0, subnet, 2);
        let dev = TestDevice::new(Medium::Ip);
        let iface = dev.install(&mut stack, HardwareAddress::Ip);
        stack.iface(iface).add_ip_addr(IpCidr::new(local, 24)).unwrap();
        for seq in 0..3 {
            stack
                .udp_socket(socket)
                .send_slice(&[subnet, seq], (remote, 1000))
                .unwrap();
        }
        // Loop each observed packet back to this interface, exchanging the
        // addresses. Both header checksums are invariant under the swap.
        for mut frame in dev.tx.borrow_mut().drain(..) {
            let (src, dst) = frame[12..20].split_at_mut(4);
            src.swap_with_slice(dst);
            dev.rx.borrow_mut().push_back(frame);
        }
        dev
    });
    let budget = NonZeroUsize::new(2).unwrap();
    let now = Instant::from_millis(1);
    assert_eq!(stack.poll_with_budget(now, budget), now);
    assert!(devices.iter().all(|d| d.rx.borrow().len() == 1));
    for expected in [[1, 0], [1, 1], [2, 0], [2, 1]] {
        assert_eq!(stack.udp_socket(socket).recv().unwrap().payload(), &expected);
    }
    assert!(stack.poll_with_budget(now, budget) > now);
    for expected in [[1, 2], [2, 2]] {
        assert_eq!(stack.udp_socket(socket).recv().unwrap().payload(), &expected);
    }
}
