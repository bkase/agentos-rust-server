// Patched wasip1 networking for Agent OS.
//
// Replaces the stock "unsupported" stubs with calls to libc socket functions.
// When linked against Agent OS's patched wasi-libc, these libc functions route
// through host_net WASM imports for full TCP networking.

#![forbid(unsafe_op_in_unsafe_fn)]

use crate::fmt;
use crate::io::{self, BorrowedCursor, IoSlice, IoSliceMut};
use crate::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, SocketAddrV6, ToSocketAddrs};
use crate::os::wasi::io::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, RawFd};
use crate::sys::fd::FileDesc;
use crate::sys::{AsInner, FromInner, IntoInner, err2io, unsupported};
use crate::time::Duration;

// C struct definitions for socket addresses
#[repr(C)]
struct sockaddr_in {
    sin_family: u16,
    sin_port: u16, // network byte order
    sin_addr: in_addr,
    sin_zero: [u8; 8],
}

#[repr(C)]
struct in_addr {
    s_addr: u32, // network byte order
}

#[repr(C)]
struct sockaddr_in6 {
    sin6_family: u16,
    sin6_port: u16, // network byte order
    sin6_flowinfo: u32,
    sin6_addr: in6_addr,
    sin6_scope_id: u32,
}

#[repr(C)]
struct in6_addr {
    s6_addr: [u8; 16],
}

#[repr(C)]
struct sockaddr_storage {
    ss_family: u16,
    __pad: [u8; 126],
}

// Constants
const AF_INET: i32 = 2;
const AF_INET6: i32 = 10;
const SOCK_STREAM: i32 = 1;
const SOL_SOCKET: i32 = 1;
const SO_ERROR: i32 = 4;
const SO_REUSEADDR: i32 = 2;
const IPPROTO_TCP: i32 = 6;
const TCP_NODELAY: i32 = 1;

// Libc socket functions (resolved from patched wasi-libc)
unsafe extern "C" {
    safe fn socket(domain: i32, type_: i32, protocol: i32) -> i32;
    safe fn bind(fd: i32, addr: *const sockaddr_storage, addrlen: u32) -> i32;
    safe fn listen(fd: i32, backlog: i32) -> i32;
    safe fn accept(fd: i32, addr: *mut sockaddr_storage, addrlen: *mut u32) -> i32;
    safe fn connect(fd: i32, addr: *const sockaddr_storage, addrlen: u32) -> i32;
    safe fn getsockname(fd: i32, addr: *mut sockaddr_storage, addrlen: *mut u32) -> i32;
    safe fn getpeername(fd: i32, addr: *mut sockaddr_storage, addrlen: *mut u32) -> i32;
    safe fn setsockopt(fd: i32, level: i32, optname: i32, optval: *const u8, optlen: u32) -> i32;
    safe fn getsockopt(fd: i32, level: i32, optname: i32, optval: *mut u8, optlen: *mut u32) -> i32;
    safe fn send(fd: i32, buf: *const u8, len: usize, flags: i32) -> isize;
    safe fn recv(fd: i32, buf: *mut u8, len: usize, flags: i32) -> isize;
    safe fn close(fd: i32) -> i32;
}

fn last_error() -> io::Error {
    // In wasi-libc, errno is a thread-local. We just return a generic error.
    // The host_net functions set errno appropriately.
    io::Error::last_os_error()
}

fn socket_addr_to_raw(addr: &SocketAddr) -> (sockaddr_storage, u32) {
    let mut storage: sockaddr_storage = unsafe { core::mem::zeroed() };
    match addr {
        SocketAddr::V4(v4) => {
            let sin = unsafe { &mut *(&mut storage as *mut sockaddr_storage as *mut sockaddr_in) };
            sin.sin_family = AF_INET as u16;
            sin.sin_port = v4.port().to_be();
            sin.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
            (storage, core::mem::size_of::<sockaddr_in>() as u32)
        }
        SocketAddr::V6(v6) => {
            let sin6 = unsafe { &mut *(&mut storage as *mut sockaddr_storage as *mut sockaddr_in6) };
            sin6.sin6_family = AF_INET6 as u16;
            sin6.sin6_port = v6.port().to_be();
            sin6.sin6_flowinfo = v6.flowinfo();
            sin6.sin6_addr.s6_addr = v6.ip().octets();
            sin6.sin6_scope_id = v6.scope_id();
            (storage, core::mem::size_of::<sockaddr_in6>() as u32)
        }
    }
}

fn raw_to_socket_addr(storage: &sockaddr_storage) -> io::Result<SocketAddr> {
    match storage.ss_family as i32 {
        AF_INET => {
            let sin = unsafe { &*(storage as *const sockaddr_storage as *const sockaddr_in) };
            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
            let port = u16::from_be(sin.sin_port);
            Ok(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        AF_INET6 => {
            let sin6 = unsafe { &*(storage as *const sockaddr_storage as *const sockaddr_in6) };
            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
            let port = u16::from_be(sin6.sin6_port);
            Ok(SocketAddr::V6(SocketAddrV6::new(ip, port, sin6.sin6_flowinfo, sin6.sin6_scope_id)))
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported address family")),
    }
}

fn create_socket(addr: &SocketAddr) -> io::Result<i32> {
    let domain = match addr {
        SocketAddr::V4(_) => AF_INET,
        SocketAddr::V6(_) => AF_INET6,
    };
    let fd = unsafe { socket(domain, SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(last_error());
    }
    // Set SO_REUSEADDR
    let one: i32 = 1;
    unsafe {
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one as *const i32 as *const u8, 4);
    }
    Ok(fd)
}

pub struct Socket(FileDesc);

impl AsInner<FileDesc> for Socket {
    #[inline]
    fn as_inner(&self) -> &FileDesc {
        &self.0
    }
}

impl IntoInner<FileDesc> for Socket {
    fn into_inner(self) -> FileDesc {
        self.0
    }
}

impl FromInner<FileDesc> for Socket {
    fn from_inner(inner: FileDesc) -> Socket {
        Socket(inner)
    }
}

impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl AsRawFd for Socket {
    #[inline]
    fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

impl IntoRawFd for Socket {
    fn into_raw_fd(self) -> RawFd {
        self.0.into_raw_fd()
    }
}

impl FromRawFd for Socket {
    unsafe fn from_raw_fd(raw_fd: RawFd) -> Self {
        unsafe { Self(FromRawFd::from_raw_fd(raw_fd)) }
    }
}

pub struct TcpStream {
    inner: Socket,
}

impl TcpStream {
    pub fn connect<A: ToSocketAddrs>(addrs: A) -> io::Result<TcpStream> {
        let mut last_err = None;
        for addr in addrs.to_socket_addrs()? {
            match Self::connect_addr(&addr) {
                Ok(s) => return Ok(s),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no addresses")
        }))
    }

    fn connect_addr(addr: &SocketAddr) -> io::Result<TcpStream> {
        let fd = create_socket(addr)?;
        let (raw_addr, addrlen) = socket_addr_to_raw(addr);
        let ret = unsafe { connect(fd, &raw_addr, addrlen) };
        if ret < 0 {
            unsafe { close(fd); }
            return Err(last_error());
        }
        Ok(TcpStream {
            inner: unsafe { Socket::from_raw_fd(fd) },
        })
    }

    pub fn connect_timeout(addr: &SocketAddr, _timeout: Duration) -> io::Result<TcpStream> {
        // Simplified: ignore timeout, do blocking connect
        Self::connect_addr(addr)
    }

    pub fn set_read_timeout(&self, _: Option<Duration>) -> io::Result<()> {
        // Not critical for basic operation
        Ok(())
    }

    pub fn set_write_timeout(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    pub fn read_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(None)
    }

    pub fn write_timeout(&self) -> io::Result<Option<Duration>> {
        Ok(None)
    }

    pub fn peek(&self, _: &mut [u8]) -> io::Result<usize> {
        unsupported()
    }

    pub fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let n = unsafe { recv(self.inner.as_raw_fd(), buf.as_mut_ptr(), buf.len(), 0) };
        if n < 0 {
            Err(last_error())
        } else {
            Ok(n as usize)
        }
    }

    pub fn read_buf(&self, buf: BorrowedCursor<'_>) -> io::Result<()> {
        self.inner.as_inner().read_buf(buf)
    }

    pub fn read_vectored(&self, bufs: &mut [IoSliceMut<'_>]) -> io::Result<usize> {
        // Use the first non-empty buffer
        for buf in bufs.iter_mut() {
            if !buf.is_empty() {
                return self.read(buf);
            }
        }
        Ok(0)
    }

    pub fn is_read_vectored(&self) -> bool {
        false
    }

    pub fn write(&self, buf: &[u8]) -> io::Result<usize> {
        let n = unsafe { send(self.inner.as_raw_fd(), buf.as_ptr(), buf.len(), 0) };
        if n < 0 {
            Err(last_error())
        } else {
            Ok(n as usize)
        }
    }

    pub fn write_vectored(&self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        // Use the first non-empty buffer
        for buf in bufs.iter() {
            if !buf.is_empty() {
                return self.write(buf);
            }
        }
        Ok(0)
    }

    pub fn is_write_vectored(&self) -> bool {
        false
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        let mut storage: sockaddr_storage = unsafe { core::mem::zeroed() };
        let mut addrlen = core::mem::size_of::<sockaddr_storage>() as u32;
        let ret = unsafe {
            getpeername(self.inner.as_raw_fd(), &mut storage, &mut addrlen)
        };
        if ret < 0 {
            return Err(last_error());
        }
        raw_to_socket_addr(&storage)
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        let mut storage: sockaddr_storage = unsafe { core::mem::zeroed() };
        let mut addrlen = core::mem::size_of::<sockaddr_storage>() as u32;
        let ret = unsafe {
            getsockname(self.inner.as_raw_fd(), &mut storage, &mut addrlen)
        };
        if ret < 0 {
            return Err(last_error());
        }
        raw_to_socket_addr(&storage)
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        let wasi_how = match how {
            Shutdown::Read => wasi::SDFLAGS_RD,
            Shutdown::Write => wasi::SDFLAGS_WR,
            Shutdown::Both => wasi::SDFLAGS_RD | wasi::SDFLAGS_WR,
        };
        unsafe { wasi::sock_shutdown(self.inner.as_raw_fd() as _, wasi_how).map_err(err2io) }
    }

    pub fn duplicate(&self) -> io::Result<TcpStream> {
        unsupported()
    }

    pub fn set_linger(&self, _: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    pub fn linger(&self) -> io::Result<Option<Duration>> {
        Ok(None)
    }

    pub fn set_nodelay(&self, nodelay: bool) -> io::Result<()> {
        let val: i32 = if nodelay { 1 } else { 0 };
        let ret = unsafe {
            setsockopt(
                self.inner.as_raw_fd(),
                IPPROTO_TCP,
                TCP_NODELAY,
                &val as *const i32 as *const u8,
                4,
            )
        };
        if ret < 0 { Err(last_error()) } else { Ok(()) }
    }

    pub fn nodelay(&self) -> io::Result<bool> {
        let mut val: i32 = 0;
        let mut len: u32 = 4;
        let ret = unsafe {
            getsockopt(
                self.inner.as_raw_fd(),
                IPPROTO_TCP,
                TCP_NODELAY,
                &mut val as *mut i32 as *mut u8,
                &mut len,
            )
        };
        if ret < 0 { Err(last_error()) } else { Ok(val != 0) }
    }

    pub fn set_ttl(&self, _: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn ttl(&self) -> io::Result<u32> {
        Ok(64)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        let mut val: i32 = 0;
        let mut len: u32 = 4;
        let ret = unsafe {
            getsockopt(
                self.inner.as_raw_fd(),
                SOL_SOCKET,
                SO_ERROR,
                &mut val as *mut i32 as *mut u8,
                &mut len,
            )
        };
        if ret < 0 {
            return Err(last_error());
        }
        if val == 0 {
            Ok(None)
        } else {
            Ok(Some(io::Error::from_raw_os_error(val)))
        }
    }

    pub fn set_nonblocking(&self, state: bool) -> io::Result<()> {
        let fdstat = unsafe {
            wasi::fd_fdstat_get(self.inner.as_inner().as_raw_fd() as wasi::Fd).map_err(err2io)?
        };
        let mut flags = fdstat.fs_flags;
        if state {
            flags |= wasi::FDFLAGS_NONBLOCK;
        } else {
            flags &= !wasi::FDFLAGS_NONBLOCK;
        }
        unsafe {
            wasi::fd_fdstat_set_flags(self.inner.as_inner().as_raw_fd() as wasi::Fd, flags)
                .map_err(err2io)
        }
    }

    #[inline]
    pub fn socket(&self) -> &Socket {
        &self.inner
    }

    pub fn into_socket(self) -> Socket {
        self.inner
    }
}

impl FromInner<Socket> for TcpStream {
    fn from_inner(socket: Socket) -> TcpStream {
        TcpStream { inner: socket }
    }
}

impl fmt::Debug for TcpStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TcpStream").field("fd", &self.inner.as_raw_fd()).finish()
    }
}

pub struct TcpListener {
    inner: Socket,
}

impl TcpListener {
    pub fn bind<A: ToSocketAddrs>(addrs: A) -> io::Result<TcpListener> {
        let mut last_err = None;
        for addr in addrs.to_socket_addrs()? {
            match Self::bind_addr(&addr) {
                Ok(l) => return Ok(l),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "no addresses")
        }))
    }

    fn bind_addr(addr: &SocketAddr) -> io::Result<TcpListener> {
        let fd = create_socket(addr)?;
        let (raw_addr, addrlen) = socket_addr_to_raw(addr);

        let ret = unsafe { bind(fd, &raw_addr, addrlen) };
        if ret < 0 {
            unsafe { close(fd); }
            return Err(last_error());
        }

        let ret = unsafe { listen(fd, 128) };
        if ret < 0 {
            unsafe { close(fd); }
            return Err(last_error());
        }

        Ok(TcpListener {
            inner: unsafe { Socket::from_raw_fd(fd) },
        })
    }

    pub fn socket_addr(&self) -> io::Result<SocketAddr> {
        let mut storage: sockaddr_storage = unsafe { core::mem::zeroed() };
        let mut addrlen = core::mem::size_of::<sockaddr_storage>() as u32;
        let ret = unsafe {
            getsockname(self.inner.as_raw_fd(), &mut storage, &mut addrlen)
        };
        if ret < 0 {
            return Err(last_error());
        }
        raw_to_socket_addr(&storage)
    }

    pub fn accept(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let mut storage: sockaddr_storage = unsafe { core::mem::zeroed() };
        let mut addrlen = core::mem::size_of::<sockaddr_storage>() as u32;
        let fd = unsafe {
            accept(self.inner.as_raw_fd(), &mut storage, &mut addrlen)
        };
        if fd < 0 {
            return Err(last_error());
        }
        let addr = raw_to_socket_addr(&storage)
            .unwrap_or(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0));
        Ok((
            TcpStream { inner: unsafe { Socket::from_raw_fd(fd) } },
            addr,
        ))
    }

    pub fn duplicate(&self) -> io::Result<TcpListener> {
        unsupported()
    }

    pub fn set_ttl(&self, _: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn ttl(&self) -> io::Result<u32> {
        Ok(64)
    }

    pub fn set_only_v6(&self, _: bool) -> io::Result<()> {
        Ok(())
    }

    pub fn only_v6(&self) -> io::Result<bool> {
        Ok(false)
    }

    pub fn take_error(&self) -> io::Result<Option<io::Error>> {
        Ok(None)
    }

    pub fn set_nonblocking(&self, state: bool) -> io::Result<()> {
        let fdstat = unsafe {
            wasi::fd_fdstat_get(self.inner.as_inner().as_raw_fd() as wasi::Fd).map_err(err2io)?
        };
        let mut flags = fdstat.fs_flags;
        if state {
            flags |= wasi::FDFLAGS_NONBLOCK;
        } else {
            flags &= !wasi::FDFLAGS_NONBLOCK;
        }
        unsafe {
            wasi::fd_fdstat_set_flags(self.inner.as_inner().as_raw_fd() as wasi::Fd, flags)
                .map_err(err2io)
        }
    }

    #[inline]
    pub fn socket(&self) -> &Socket {
        &self.inner
    }

    pub fn into_socket(self) -> Socket {
        self.inner
    }
}

impl AsInner<Socket> for TcpListener {
    #[inline]
    fn as_inner(&self) -> &Socket {
        &self.inner
    }
}

impl IntoInner<Socket> for TcpListener {
    fn into_inner(self) -> Socket {
        self.inner
    }
}

impl FromInner<Socket> for TcpListener {
    fn from_inner(inner: Socket) -> TcpListener {
        TcpListener { inner }
    }
}

impl fmt::Debug for TcpListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TcpListener").field("fd", &self.inner.as_raw_fd()).finish()
    }
}

pub struct UdpSocket {
    inner: Socket,
}

impl UdpSocket {
    pub fn bind<A: ToSocketAddrs>(_: A) -> io::Result<UdpSocket> { unsupported() }
    pub fn peer_addr(&self) -> io::Result<SocketAddr> { unsupported() }
    pub fn socket_addr(&self) -> io::Result<SocketAddr> { unsupported() }
    pub fn recv_from(&self, _: &mut [u8]) -> io::Result<(usize, SocketAddr)> { unsupported() }
    pub fn peek_from(&self, _: &mut [u8]) -> io::Result<(usize, SocketAddr)> { unsupported() }
    pub fn send_to(&self, _: &[u8], _: &SocketAddr) -> io::Result<usize> { unsupported() }
    pub fn duplicate(&self) -> io::Result<UdpSocket> { unsupported() }
    pub fn set_read_timeout(&self, _: Option<Duration>) -> io::Result<()> { unsupported() }
    pub fn set_write_timeout(&self, _: Option<Duration>) -> io::Result<()> { unsupported() }
    pub fn read_timeout(&self) -> io::Result<Option<Duration>> { unsupported() }
    pub fn write_timeout(&self) -> io::Result<Option<Duration>> { unsupported() }
    pub fn set_broadcast(&self, _: bool) -> io::Result<()> { unsupported() }
    pub fn broadcast(&self) -> io::Result<bool> { unsupported() }
    pub fn set_multicast_loop_v4(&self, _: bool) -> io::Result<()> { unsupported() }
    pub fn multicast_loop_v4(&self) -> io::Result<bool> { unsupported() }
    pub fn set_multicast_ttl_v4(&self, _: u32) -> io::Result<()> { unsupported() }
    pub fn multicast_ttl_v4(&self) -> io::Result<u32> { unsupported() }
    pub fn set_multicast_loop_v6(&self, _: bool) -> io::Result<()> { unsupported() }
    pub fn multicast_loop_v6(&self) -> io::Result<bool> { unsupported() }
    pub fn join_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> { unsupported() }
    pub fn join_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> { unsupported() }
    pub fn leave_multicast_v4(&self, _: &Ipv4Addr, _: &Ipv4Addr) -> io::Result<()> { unsupported() }
    pub fn leave_multicast_v6(&self, _: &Ipv6Addr, _: u32) -> io::Result<()> { unsupported() }
    pub fn set_ttl(&self, _: u32) -> io::Result<()> { unsupported() }
    pub fn ttl(&self) -> io::Result<u32> { unsupported() }
    pub fn take_error(&self) -> io::Result<Option<io::Error>> { unsupported() }
    pub fn set_nonblocking(&self, _: bool) -> io::Result<()> { unsupported() }
    pub fn recv(&self, _: &mut [u8]) -> io::Result<usize> { unsupported() }
    pub fn peek(&self, _: &mut [u8]) -> io::Result<usize> { unsupported() }
    pub fn send(&self, _: &[u8]) -> io::Result<usize> { unsupported() }
    pub fn connect<A: ToSocketAddrs>(&self, _: A) -> io::Result<()> { unsupported() }
    #[inline]
    pub fn socket(&self) -> &Socket { &self.inner }
    pub fn into_socket(self) -> Socket { self.inner }
}

impl AsInner<Socket> for UdpSocket {
    #[inline]
    fn as_inner(&self) -> &Socket { &self.inner }
}
impl IntoInner<Socket> for UdpSocket {
    fn into_inner(self) -> Socket { self.inner }
}
impl FromInner<Socket> for UdpSocket {
    fn from_inner(inner: Socket) -> UdpSocket { UdpSocket { inner } }
}
impl fmt::Debug for UdpSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UdpSocket").field("fd", &self.inner.as_raw_fd()).finish()
    }
}

pub struct LookupHost(!);

impl Iterator for LookupHost {
    type Item = SocketAddr;
    fn next(&mut self) -> Option<SocketAddr> {
        self.0
    }
}

pub fn lookup_host(_host: &str, _port: u16) -> io::Result<LookupHost> {
    unsupported()
}
