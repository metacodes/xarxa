#![cfg(all(
    feature = "threaded",
    feature = "tcp-listener",
    feature = "loopback",
    feature = "medium-ip",
    feature = "ipv4"
))]

#[path = "../src/test_device.rs"]
mod test_device;

use core::num::NonZeroUsize;
use std::sync::mpsc::TryRecvError;
use std::task::Waker;
use xarxa::iface::Medium;
use xarxa::tcp::{RecvError, State};
use xarxa::threaded::{self, TcpCommand};
use xarxa::time::Instant;
use xarxa::wire::{HardwareAddress, IpCidr, Ipv4Addr};
use xarxa::{Stack, StaticPool};

#[test]
fn short_write_and_half_close_deliver_data_before_eof() {
    let mut stack = Stack::new(Box::leak(Box::new(StaticPool::<1500, 16>::new())), 1);
    let iface = test_device::TestDevice::new(Medium::Ip).install(&mut stack, HardwareAddress::Ip);
    let local = Ipv4Addr::new(192, 0, 2, 1);
    stack.iface(iface).add_ip_addr(IpCidr::new(local.into(), 24)).unwrap();
    let listener = stack.add_tcp_listener().unwrap();
    stack.tcp_listener(listener).listen(8080).unwrap();
    let client = stack.add_tcp_socket(128, 128).unwrap();
    let server = stack.add_tcp_socket(128, 128).unwrap();
    stack.tcp_socket(client).connect((local, 8080), 0).unwrap();

    for tick in 0..20 {
        stack.poll(Instant::from_millis(tick));
        if let Some(token) = stack.tcp_listener(listener).accept() {
            stack.tcp_socket(server).accept(token).unwrap();
        }
    }
    assert_eq!(stack.tcp_socket(client).state(), State::Established);
    assert_eq!(stack.tcp_socket(server).state(), State::Established);
    let chunk = NonZeroUsize::new(13).unwrap();
    let (writer, mut writer_net) = threaded::tcp(client, NonZeroUsize::MIN, chunk, Waker::noop().clone());
    let (reader, mut reader_net) = threaded::tcp(server, NonZeroUsize::MIN, chunk, Waker::noop().clone());
    let data: Box<[u8]> = (0..255).collect();
    let write = writer.try_send(TcpCommand::Write(data.clone())).unwrap();
    assert!(writer_net.poll(&mut stack));
    let (TcpCommand::Write(original), Ok(n)) = write.recv().unwrap() else {
        panic!("write failed")
    };
    assert_eq!(original, data);
    assert_eq!(n, 128);
    let close = writer.try_send(TcpCommand::Close).unwrap();
    assert!(writer_net.poll(&mut stack));
    assert!(close.recv().unwrap().1.is_ok());

    let mut received = Vec::new();
    let mut eof = false;
    for tick in 20..2000 {
        stack.poll(Instant::from_millis(tick));
        reader_net.poll(&mut stack);
        // Let the reader's queue fill before taking another chunk.
        if tick % 5 != 0 {
            continue;
        }
        match reader.try_recv() {
            Ok(Ok(bytes)) => {
                assert!(!eof);
                assert!(bytes.len() <= chunk.get());
                received.extend_from_slice(&bytes);
            }
            Ok(Err(RecvError::Finished)) => {
                assert!(!eof);
                assert_eq!(&received, &data[..n]);
                eof = true;
            }
            Err(TryRecvError::Disconnected) => {
                assert!(eof);
                return;
            }
            Err(TryRecvError::Empty) => (),
            Ok(Err(error)) => panic!("receive failed: {error}"),
        }
    }
    panic!("receive channel stayed open after FIN");
}
