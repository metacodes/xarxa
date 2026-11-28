//! Linux network-device ioctl argument shared by the host drivers.
use std::io;
use std::os::fd::RawFd;

// The kernel copies an entire struct ifreq, even for an ioctl returning a
// single integer. Match its native size and alignment and initialize every byte.
#[repr(C)]
pub(super) struct IfReq {
    _align: [libc::ifreq; 0],
    name: [u8; libc::IF_NAMESIZE],
    data: [u8; size_of::<libc::ifreq>() - libc::IF_NAMESIZE],
}

impl IfReq {
    pub(super) fn new(name: &str) -> io::Result<Self> {
        if name.len() >= libc::IF_NAMESIZE || name.as_bytes().contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid interface name"));
        }
        let mut req = Self {
            _align: [],
            name: [0; libc::IF_NAMESIZE],
            data: [0; size_of::<libc::ifreq>() - libc::IF_NAMESIZE],
        };
        req.name[..name.len()].copy_from_slice(name.as_bytes());
        Ok(req)
    }

    #[cfg(any(feature = "medium-ip", feature = "medium-ethernet"))]
    pub(super) fn attach_tun(&mut self, fd: RawFd, flags: i16) -> io::Result<()> {
        self.data[..2].copy_from_slice(&flags.to_ne_bytes());
        self.ioctl(fd, libc::TUNSETIFF as _).map(|_| ())
    }

    pub(super) fn mtu(&mut self, fd: RawFd) -> io::Result<usize> {
        self.ioctl(fd, libc::SIOCGIFMTU as _).map(|mtu| mtu as usize)
    }

    #[cfg(any(feature = "medium-ethernet", feature = "medium-ieee802154"))]
    pub(super) fn index(&mut self, fd: RawFd) -> io::Result<i32> {
        self.ioctl(fd, libc::SIOCGIFINDEX as _)
    }

    fn ioctl(&mut self, fd: RawFd, cmd: libc::c_ulong) -> io::Result<i32> {
        // SAFETY: the callers use Linux ifreq ioctls. The native-size argument
        // remains exclusively borrowed throughout this synchronous call.
        let res = unsafe { libc::ioctl(fd, cmd as _, self as *mut Self) };
        if res == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(i32::from_ne_bytes(self.data[..4].try_into().unwrap()))
    }
}

const _: () = {
    assert!(size_of::<IfReq>() == size_of::<libc::ifreq>());
    assert!(align_of::<IfReq>() == align_of::<libc::ifreq>());
    assert!(core::mem::offset_of!(IfReq, data) == core::mem::offset_of!(libc::ifreq, ifr_ifru));
};
