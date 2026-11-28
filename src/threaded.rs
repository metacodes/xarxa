//! Bounded socket I/O for applications with several threads.
//!
//! The network thread owns the stack and its drivers. Configure a socket there,
//! then give its application thread a [`Socket`] and keep the matching
//! [`Poller`] alongside the stack. Pass the network thread's waker to the
//! constructor. A submission or a read that frees queue space wakes it.
//!
//! On each network event, call [`Stack::poll`] and then [`Poller::poll`] for
//! each shared socket. Poll the stack again if any socket made progress.
//! Each socket has its own bounded queues. A slow reader can hold up to
//! `depth` received messages and one waiting to enter its queue. Packet
//! messages retain ownership of their pool buffers across the thread boundary.
//!
//! The stack's socket handle remains owned by the network thread. Drop its
//! poller before removing or reusing the handle. For a TCP server, accept the
//! token from the listener into a TCP socket on the network thread, then give
//! the application the handle returned by `threaded::tcp`.

use core::num::NonZeroUsize;
use std::sync::mpsc::{self, Receiver, RecvError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Mutex, TryLockError};
use std::task::{Poll, Waker};

use crate::Stack;

struct Request<T, A> {
    value: T,
    reply: mpsc::Sender<A>,
}

// Fields drop in declaration order. Wake the owner after the application's
// channel endpoints have disconnected, so it can release a waiting packet.
struct WakeOnDrop(Waker);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.wake_by_ref();
    }
}

/// Application side of a shared socket. May be shared with `Arc`.
pub struct Socket<T, A, R> {
    send: SyncSender<Request<T, A>>,
    recv: Mutex<Receiver<R>>,
    wake: WakeOnDrop,
}

impl<T, A, R> Socket<T, A, R> {
    /// Submit one operation, returning its completion. A full queue hands
    /// back the original operation. A successful submission completes after
    /// the next network poll, with the ordinary socket operation's result.
    pub fn try_send(&self, value: T) -> Result<Receiver<A>, TrySendError<T>> {
        let (reply, result) = mpsc::channel();
        self.send.try_send(Request { value, reply }).map_err(|e| match e {
            TrySendError::Full(req) => TrySendError::Full(req.value),
            TrySendError::Disconnected(req) => TrySendError::Disconnected(req.value),
        })?;
        self.wake.0.wake_by_ref();
        Ok(result)
    }

    /// Take the next incoming message if one is ready.
    pub fn try_recv(&self) -> Result<R, TryRecvError> {
        let value = match self.recv.try_lock() {
            Ok(rx) => rx.try_recv()?,
            Err(TryLockError::WouldBlock) => return Err(TryRecvError::Empty),
            Err(TryLockError::Poisoned(e)) => e.into_inner().try_recv()?,
        };
        self.wake.0.wake_by_ref();
        Ok(value)
    }

    /// Wait on the application thread for an incoming message.
    pub fn recv(&self) -> Result<R, RecvError> {
        let value = self.recv.lock().unwrap().recv()?;
        self.wake.0.wake_by_ref();
        Ok(value)
    }
}

/// Network side of one socket. Dropping it disconnects the application.
pub struct Poller {
    service: Box<dyn FnMut(&mut Stack<'_>) -> bool + Send>,
}

impl Poller {
    /// Service at most one queue's depth in each direction. Returns whether
    /// work was done. Never waits for an application to receive or send.
    pub fn poll(&mut self, stack: &mut Stack<'_>) -> bool {
        (self.service)(stack)
    }
}

fn channel<T: Send + 'static, A: Send + 'static, R: Send + 'static>(
    depth: NonZeroUsize,
    wake: Waker,
    mut send: impl FnMut(&mut Stack<'_>, T) -> A + Send + 'static,
    mut receive: impl FnMut(&mut Stack<'_>) -> Poll<Option<R>> + Send + 'static,
) -> (Socket<T, A, R>, Poller) {
    let depth = depth.get();
    let (tx, requests) = mpsc::sync_channel::<Request<T, A>>(depth);
    let (received, rx) = mpsc::sync_channel(depth);
    let mut waiting = None;
    let mut received = Some(received);
    let service = Box::new(move |stack: &mut Stack<'_>| {
        let mut progress = false;
        for _ in 0..depth {
            let request = match requests.try_recv() {
                Ok(request) => request,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    waiting = None;
                    received = None;
                    return progress;
                }
            };
            let _ = request.reply.send(send(stack, request.value));
            progress = true;
        }
        for _ in 0..depth {
            let Some(ref tx) = received else { break };
            let value = match waiting.take().map_or_else(|| receive(stack), |v| Poll::Ready(Some(v))) {
                Poll::Ready(Some(value)) => value,
                Poll::Pending => break,
                Poll::Ready(None) => {
                    received = None;
                    break;
                }
            };
            match tx.try_send(value) {
                Ok(()) => progress = true,
                Err(TrySendError::Full(value)) => {
                    waiting = Some(value);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    received = None;
                    break;
                }
            }
        }
        progress
    });
    (
        Socket {
            send: tx,
            recv: Mutex::new(rx),
            wake: WakeOnDrop(wake),
        },
        Poller { service },
    )
}

/// Storage for one outgoing datagram or raw packet.
#[cfg(any(feature = "udp", feature = "_raw"))]
#[derive(Debug)]
pub enum Packet {
    /// Transfer a buffer from this stack's pool, without copying the payload.
    Owned(crate::Buf),
    /// Copy application bytes into a pool buffer during the send operation.
    Bytes(Box<[u8]>),
}

#[cfg(feature = "udp")]
pub type UdpSocket = Socket<
    (Packet, crate::udp::UdpMetadata),
    Result<(), (crate::udp::SendError, Packet)>,
    Result<crate::udp::RecvPacket, crate::udp::RecvError>,
>;

/// Share a bound UDP socket. Received datagrams keep their addresses and
/// metadata. A refused send returns its packet for a retry.
#[cfg(feature = "udp")]
pub fn udp(handle: crate::udp::UdpHandle, depth: NonZeroUsize, wake: Waker) -> (UdpSocket, Poller) {
    channel(
        depth,
        wake,
        move |stack, (packet, meta)| {
            let mut socket = stack.udp_socket(handle);
            match packet {
                Packet::Owned(buf) => socket.send_buf(buf, meta).map_err(|(e, buf)| (e, Packet::Owned(buf))),
                Packet::Bytes(bytes) => socket.send_slice(&bytes, meta).map_err(|e| (e, Packet::Bytes(bytes))),
            }
        },
        move |stack| match stack.udp_socket(handle).recv() {
            Err(crate::udp::RecvError::Exhausted) => Poll::Pending,
            Err(crate::udp::RecvError::InvalidState) => Poll::Ready(None),
            value => Poll::Ready(Some(value)),
        },
    )
}

#[cfg(feature = "_raw")]
pub type RawSocket = Socket<Packet, Result<(), (crate::raw::SendError, Packet)>, crate::Buf>;

/// Share a bound IP or Ethernet raw socket. Both directions support owned packets.
#[cfg(feature = "_raw")]
pub fn raw(handle: crate::raw::RawHandle, depth: NonZeroUsize, wake: Waker) -> (RawSocket, Poller) {
    channel(
        depth,
        wake,
        move |stack, packet| {
            let mut socket = stack.raw_socket(handle);
            match packet {
                Packet::Owned(buf) => socket.send_buf(buf).map_err(|(e, buf)| (e, Packet::Owned(buf))),
                Packet::Bytes(bytes) => socket.send_slice(&bytes).map_err(|e| (e, Packet::Bytes(bytes))),
            }
        },
        move |stack| match stack.raw_socket(handle).recv() {
            Ok(packet) => Poll::Ready(Some(packet)),
            Err(crate::raw::RecvError::Exhausted) => Poll::Pending,
            Err(_) => Poll::Ready(None),
        },
    )
}

/// Application operations on a shared TCP connection.
#[cfg(feature = "tcp")]
#[derive(Debug)]
pub enum TcpCommand {
    /// Write as much of the provided buffer as the socket will take.
    Write(Box<[u8]>),
    /// Close the transmit half after previously accepted bytes have been sent.
    Close,
    /// Reset the connection.
    Abort,
}

#[cfg(feature = "tcp")]
pub type TcpSocket =
    Socket<TcpCommand, (TcpCommand, Result<usize, crate::tcp::SendError>), Result<Box<[u8]>, crate::tcp::RecvError>>;

/// Share a connecting or established TCP socket. A write completion returns
/// the original command and byte count, so the caller can retry a short write.
/// Each receive contains at most `chunk_size` bytes. A receive error follows
/// any remaining data once when the connection's receive half closes.
#[cfg(feature = "tcp")]
pub fn tcp(
    handle: crate::tcp::TcpHandle,
    depth: NonZeroUsize,
    chunk_size: NonZeroUsize,
    wake: Waker,
) -> (TcpSocket, Poller) {
    let mut finished = false;
    channel(
        depth,
        wake,
        move |stack, command| {
            let mut socket = stack.tcp_socket(handle);
            let result = match &command {
                TcpCommand::Write(bytes) => socket.send_slice(bytes),
                TcpCommand::Close => {
                    socket.close();
                    Ok(0)
                }
                TcpCommand::Abort => {
                    socket.abort();
                    Ok(0)
                }
            };
            (command, result)
        },
        move |stack| {
            let mut socket = stack.tcp_socket(handle);
            if finished {
                return Poll::Ready(None);
            }
            if matches!(
                socket.state(),
                crate::tcp::State::SynSent | crate::tcp::State::SynReceived
            ) {
                return Poll::Pending;
            }
            match socket.recv(|bytes| {
                let n = bytes.len().min(chunk_size.get());
                (n, (n != 0).then(|| Box::from(&bytes[..n])))
            }) {
                Ok(Some(bytes)) => Poll::Ready(Some(Ok(bytes))),
                Ok(None) => Poll::Pending,
                Err(error) => {
                    finished = true;
                    Poll::Ready(Some(Err(error)))
                }
            }
        },
    )
}

#[cfg(all(test, feature = "udp", feature = "medium-ip", feature = "ipv4"))]
mod tests {
    use super::*;
    use crate::iface::Medium;
    use crate::test_device::TestDevice;
    use crate::wire::{HardwareAddress, IpCidr, Ipv4Addr, Ipv4Packet, ListenSocketAddr, SocketAddr, UdpPacket};

    #[test]
    fn queued_receives_preserve_order_and_disconnect() {
        let dev = TestDevice::new(Medium::Ip);
        let mut stack = Stack::new(crate::buffers::test_pool(), 0);
        let iface = dev.install(&mut stack, HardwareAddress::Ip);
        let local = Ipv4Addr::new(10, 0, 0, 1);
        let remote = Ipv4Addr::new(10, 0, 0, 2);
        stack.iface(iface).add_ip_addr(IpCidr::new(local.into(), 24)).unwrap();
        let socket = stack.add_udp_socket().unwrap();
        stack
            .udp_socket(socket)
            .bind(4321, ListenSocketAddr::UNSPECIFIED)
            .unwrap();
        let (app, mut net) = udp(socket, NonZeroUsize::MIN, Waker::noop().clone());

        for byte in 1..=3 {
            stack.udp_socket(socket).send_slice(&[byte], (remote, 4321)).unwrap();
            let mut frame = dev.tx.borrow_mut().pop().unwrap();
            let mut ip = Ipv4Packet::new_checked(&mut frame).unwrap();
            ip.set_src_addr(remote);
            ip.set_dst_addr(local);
            dev.rx.borrow_mut().push_back(frame);
        }
        stack.poll(crate::time::Instant::ZERO);
        for expected in 1..=3 {
            assert!(net.poll(&mut stack));
            let packet = std::thread::scope(|scope| scope.spawn(|| app.recv().unwrap().unwrap()).join().unwrap());
            assert_eq!(packet.payload(), &[expected]);
            assert_eq!(packet.meta().remote_addr, SocketAddr::new(remote.into(), 4321));
        }
        assert!(!net.poll(&mut stack));
        drop(net);
        assert!(matches!(app.try_recv(), Err(TryRecvError::Disconnected)));
    }

    #[test]
    fn independent_senders_keep_ownership_under_backpressure() {
        let dev = TestDevice::new(Medium::Ip);
        let mut stack = Stack::new(crate::buffers::test_pool(), 0);
        let iface = dev.install(&mut stack, HardwareAddress::Ip);
        let local = Ipv4Addr::new(10, 0, 0, 1);
        let remote = Ipv4Addr::new(10, 0, 0, 2);
        stack.iface(iface).add_ip_addr(IpCidr::new(local.into(), 24)).unwrap();
        let endpoints = [1234, 1235].map(|port| {
            let socket = stack.add_udp_socket().unwrap();
            stack
                .udp_socket(socket)
                .bind(port, ListenSocketAddr::UNSPECIFIED)
                .unwrap();
            udp(socket, NonZeroUsize::MIN, Waker::noop().clone())
        });
        let [(a, mut net_a), (b, mut net_b)] = endpoints;
        let dst: crate::udp::UdpMetadata = SocketAddr::new(remote.into(), 4321).into();
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let submit = || {
                let ticket = a.try_send((Packet::Bytes(Box::from(*b"one")), dst)).unwrap();
                assert!(matches!(
                    a.try_send((Packet::Bytes(Box::from(*b"extra")), dst)),
                    Err(TrySendError::Full(_))
                ));
                ready.wait();
                ticket
            };
            let a_ticket = scope.spawn(submit);
            ready.wait();
            let b_ticket = scope
                .spawn(|| b.try_send((Packet::Bytes(Box::from(*b"two")), dst)).unwrap())
                .join()
                .unwrap();
            let a_ticket = a_ticket.join().unwrap();
            assert!(net_b.poll(&mut stack));
            assert!(b_ticket.recv().unwrap().is_ok());
            dev.room.set(Some(0));
            assert!(net_a.poll(&mut stack));
            let (error, Packet::Bytes(bytes)) = a_ticket.recv().unwrap().unwrap_err() else {
                panic!()
            };
            assert_eq!(error, crate::udp::SendError::DeviceBusy);
            assert_eq!(&*bytes, b"one");
        });
        let mut frames = dev.tx.borrow_mut();
        assert_eq!(frames.len(), 1);
        let mut ip = Ipv4Packet::new_checked(&mut frames[0]).unwrap();
        let packet = UdpPacket::new_checked(ip.payload_mut()).unwrap();
        assert_eq!(packet.src_port(), 1235);
        assert_eq!(packet.payload(), b"two");
    }
}
