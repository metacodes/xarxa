use std::fs::File;
use std::io;
use std::os::unix::io::{AsRawFd, RawFd};

use crate::driver::{Capabilities, Driver};
use crate::driver::{DriverBuf, RxWanted};
#[cfg(any(target_os = "linux", target_os = "android"))]
use crate::iface::Medium;
#[cfg(all(feature = "medium-ethernet", any(target_os = "linux", target_os = "android")))]
use crate::wire::ETHERNET_HEADER_LEN;
use crate::wire::HardwareAddress;

#[cfg(any(target_os = "linux", target_os = "android"))]
use super::ifreq::IfReq;

/// A driver for a virtual TUN (IP) or TAP (Ethernet) interface.
#[cfg_attr(feature = "defmt", derive(defmt::Format))]
#[derive(Debug)]
pub struct TunTapDriver {
    #[cfg_attr(feature = "defmt", defmt(Debug2Format))]
    lower: TapFd,
    #[cfg(feature = "tcp-segmentation-offload")]
    vnet_header: bool,
    mtu: usize,
    hardware_addr: HardwareAddress,
    /// The buffer the next frame is received into, given by the stack.
    rx_buf: Option<DriverBuf>,
}

#[derive(Debug)]
enum TapFd {
    File(File),
    Raw(RawFd),
}

impl AsRawFd for TunTapDriver {
    fn as_raw_fd(&self) -> RawFd {
        match &self.lower {
            TapFd::File(file) => file.as_raw_fd(),
            TapFd::Raw(fd) => *fd,
        }
    }
}

impl TunTapDriver {
    /// Attaches to a Linux or Android TUN/TAP interface called `name`, or creates it if it does not exist.
    ///
    /// `hardware_addr` is the address the interface reports to the stack, and picks the
    /// medium: [`HardwareAddress::Ip`] opens a TUN interface, an Ethernet address opens a
    /// TAP one.
    ///
    /// If `name` is a persistent interface configured with UID of the current user,
    /// no special privileges are needed. Otherwise, this requires superuser privileges
    /// or a corresponding capability set on the executable.
    pub fn new(name: &str, hardware_addr: HardwareAddress) -> io::Result<TunTapDriver> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::fs::OpenOptions;
            use std::os::unix::fs::OpenOptionsExt;

            let medium = hardware_addr.medium();
            let mut ifreq = IfReq::new(name)?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open("/dev/net/tun")?;
            Self::attach_interface_ifreq(file.as_raw_fd(), medium, &mut ifreq)?;
            let mtu = Self::mtu_ifreq(medium, &mut ifreq)?;
            Self::from_file(file, hardware_addr, mtu)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (name, hardware_addr);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "use a TUN/TAP file descriptor on this platform",
            ))
        }
    }

    /// Attaches to a TUN/TAP interface specified by file descriptor `fd`.
    ///
    /// On platforms like Android, a file descriptor to a tun interface is exposed.
    /// On these platforms, a TunTapDriver cannot be instantiated with a name.
    ///
    /// `hardware_addr` is the address the interface reports to the stack, and picks the
    /// medium, as in [`new`](Self::new).
    pub fn from_fd(fd: RawFd, hardware_addr: HardwareAddress, mtu: usize) -> io::Result<TunTapDriver> {
        Ok(Self::with_fd(TapFd::Raw(fd), hardware_addr, mtu))
    }

    /// Take ownership of an open, nonblocking TUN/TAP file carrying ordinary
    /// frames. The MTU includes any link header.
    pub fn from_file(file: File, hardware_addr: HardwareAddress, mtu: usize) -> io::Result<Self> {
        #[cfg(feature = "medium-ieee802154")]
        if matches!(hardware_addr, HardwareAddress::Ieee802154(_)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported TUN/TAP medium",
            ));
        }
        Ok(Self::with_fd(TapFd::File(file), hardware_addr, mtu))
    }

    fn with_fd(lower: TapFd, hardware_addr: HardwareAddress, mtu: usize) -> Self {
        Self {
            lower,
            mtu,
            hardware_addr,
            #[cfg(feature = "tcp-segmentation-offload")]
            vnet_header: false,
            rx_buf: None,
        }
    }

    /// Take ownership of a nonblocking Linux TUN/TAP file opened with
    /// `IFF_NO_PI | IFF_VNET_HDR`, a native-endian 10-byte virtio header,
    /// and host-to-userspace offloads disabled (`TUNSETOFFLOAD = 0`).
    /// `mtu` includes any Ethernet header, as in [`Capabilities`].
    ///
    /// The kernel segments writes submitted by the stack. The pool needs
    /// room for the virtio header and more than one MSS to use offload.
    #[cfg(all(
        feature = "tcp-segmentation-offload",
        any(target_os = "linux", target_os = "android")
    ))]
    pub fn from_file_with_vnet_header(
        file: std::fs::File,
        hardware_addr: HardwareAddress,
        mtu: usize,
    ) -> io::Result<Self> {
        let mut driver = Self::from_file(file, hardware_addr, mtu)?;
        driver.vnet_header = true;
        Ok(driver)
    }

    #[cfg(feature = "tcp-segmentation-offload")]
    fn send_vnet(&mut self, mut buf: DriverBuf, header: [u8; super::vnet::LEN]) -> Result<(), DriverBuf> {
        if !buf.ensure_headroom(header.len()) {
            return Err(buf);
        }
        buf.push_front(header.len());
        buf[..header.len()].copy_from_slice(&header);
        match self.send(&buf) {
            Ok(n) if n == buf.len() => Ok(()),
            _ => {
                buf.pull_front(header.len());
                Err(buf)
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn attach_interface_ifreq(lower: libc::c_int, medium: Medium, ifr: &mut IfReq) -> io::Result<()> {
        let mode = match medium {
            #[cfg(feature = "medium-ip")]
            Medium::Ip => libc::IFF_TUN,
            #[cfg(feature = "medium-ethernet")]
            Medium::Ethernet => libc::IFF_TAP,
            #[cfg(feature = "medium-ieee802154")]
            Medium::Ieee802154 => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "TUN/TAP interfaces do not carry IEEE 802.15.4 frames",
                ));
            }
        };
        ifr.attach_tun(lower, (mode | libc::IFF_NO_PI) as i16)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn mtu_ifreq(medium: Medium, ifr: &mut IfReq) -> io::Result<usize> {
        let lower = unsafe {
            let lower = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_IP);
            if lower == -1 {
                return Err(io::Error::last_os_error());
            }
            lower
        };

        let ip_mtu = ifr.mtu(lower);

        unsafe {
            libc::close(lower);
        }

        // Propagate error after close, to ensure we always close.
        let ip_mtu = ip_mtu?;

        // SIOCGIFMTU returns the IP MTU (typically 1500 bytes.)
        // xarxa counts the entire Ethernet packet in the MTU, so add the Ethernet header size to it.
        let mtu = match medium {
            #[cfg(feature = "medium-ip")]
            Medium::Ip => ip_mtu,
            #[cfg(feature = "medium-ethernet")]
            Medium::Ethernet => ip_mtu + ETHERNET_HEADER_LEN,
            #[cfg(feature = "medium-ieee802154")]
            Medium::Ieee802154 => unreachable!(),
        };

        Ok(mtu)
    }

    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        unsafe {
            let len = libc::read(self.as_raw_fd(), buffer.as_mut_ptr() as *mut libc::c_void, buffer.len());
            if len == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(len as usize)
        }
    }

    fn send(&mut self, buffer: &[u8]) -> io::Result<usize> {
        unsafe {
            let len = libc::write(self.as_raw_fd(), buffer.as_ptr() as *const libc::c_void, buffer.len());
            if len == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(len as usize)
        }
    }
}

impl Drop for TunTapDriver {
    fn drop(&mut self) {
        if let TapFd::Raw(fd) = self.lower {
            unsafe {
                libc::close(fd);
            }
        }
    }
}

impl Driver for TunTapDriver {
    fn capabilities(&self) -> Capabilities {
        let mut caps = Capabilities::default();
        caps.medium = self.hardware_addr.medium().into();
        caps.max_transmission_unit = self.mtu;
        #[cfg(feature = "tx-scatter-gather")]
        {
            caps.tx_scatter_gather = matches!(self.lower, TapFd::File(_));
        }
        #[cfg(feature = "tcp-segmentation-offload")]
        if self.vnet_header {
            caps.tx_headroom = super::vnet::LEN;
            #[cfg(feature = "tx-scatter-gather")]
            {
                caps.tx_scatter_gather = false;
            }
            caps.tcp_segmentation = crate::driver::TcpSegmentation {
                ipv4: u16::MAX,
                ipv6: u16::MAX,
            };
        }
        caps
    }

    fn hardware_address(&self) -> crate::driver::HardwareAddress {
        self.hardware_addr.to_driver().unwrap()
    }

    fn rx_wanted(&mut self) -> RxWanted {
        // It reads frames into one buffer, so without it, it can't receive.
        let starved = self.rx_buf.is_none();
        RxWanted {
            count: starved as usize,
            starved,
        }
    }

    fn rx_give(&mut self, buf: DriverBuf) {
        self.rx_buf = Some(buf);
    }

    fn receive(&mut self) -> Option<DriverBuf> {
        let Some(mut buf) = self.rx_buf.take() else {
            // No buffer: drop the frame, if there is one, rather than leave it
            // pending. A short read takes the whole frame.
            let _ = self.recv(&mut [0]);
            return None;
        };
        buf.set_len(buf.capacity());
        match self.recv(&mut buf[..]) {
            Ok(size) => {
                buf.set_len(size);
                #[cfg(feature = "tcp-segmentation-offload")]
                if self.vnet_header {
                    if size < super::vnet::LEN || buf[0] & 1 != 0 || buf[1] != 0 {
                        self.rx_buf = Some(buf);
                        return None;
                    }
                    buf.pull_front(super::vnet::LEN);
                }
                Some(buf)
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                self.rx_buf = Some(buf);
                None
            }
            Err(err) => core::panic!("{}", err),
        }
    }

    fn transmit(&mut self, buf: DriverBuf) -> Result<(), DriverBuf> {
        #[cfg(feature = "tcp-segmentation-offload")]
        if self.vnet_header {
            return self.send_vnet(buf, [0; super::vnet::LEN]);
        }
        match self.send(&buf) {
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                debug!("phy: tx failed due to WouldBlock");
                Err(buf)
            }
            Err(err) => core::panic!("{}", err),
        }
    }

    #[cfg(feature = "tx-scatter-gather")]
    fn transmit_vectored(&mut self, header: &[u8], payload: [&[u8]; 2], _: crate::driver::PacketMeta) -> bool {
        use std::io::{IoSlice, Write};

        let TapFd::File(file) = &mut self.lower else {
            return false;
        };
        #[cfg(feature = "tcp-segmentation-offload")]
        if self.vnet_header {
            return false;
        }
        let slices = [IoSlice::new(header), IoSlice::new(payload[0]), IoSlice::new(payload[1])];
        let count = if payload[1].is_empty() { 2 } else { 3 };
        match file.write_vectored(&slices[..count]) {
            Ok(n) => n == header.len() + payload[0].len() + payload[1].len(),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
            Err(err) => core::panic!("{}", err),
        }
    }

    #[cfg(feature = "tcp-segmentation-offload")]
    fn transmit_segmented(&mut self, mut buf: DriverBuf, mss: u16) -> Result<(), DriverBuf> {
        if !self.vnet_header || mss == 0 {
            return Err(buf);
        }
        let link_len = crate::iface::link_header_len(self.hardware_addr.medium());
        let Some(header) = super::vnet::tcp_header(&mut buf, link_len, mss) else {
            return Err(buf);
        };
        self.send_vnet(buf, header).map_err(|mut buf| {
            super::vnet::clear_checksums(&mut buf, link_len, header);
            buf
        })
    }

    fn can_transmit(&mut self) -> bool {
        true
    }
}
