//! Only tcpip_thread calls the raw resolver. No pointer to application
//! storage outlives the call that supplied it.
#[cfg(not(feature = "f1-local"))]
use crate::net_wait::connected;
use crate::net_wait::Resolver;
#[cfg(not(feature = "f1-local"))]
use core::mem::size_of;
use core::{ffi::c_void, ptr};
use esp_idf_sys as sys;
use std::net::Ipv4Addr;
#[cfg(not(feature = "f1-local"))]
use std::{io, net::TcpStream, os::fd::FromRawFd};

static DNS: Resolver = Resolver::new();

// lwip/tcpip.h. Not emitted by esp-idf-sys. err_t is s8_t in this SDK.
unsafe extern "C" {
    fn tcpip_try_callback(f: unsafe extern "C" fn(*mut c_void), ctx: *mut c_void) -> sys::err_t;
}

pub(super) fn resolve(host: &str, left: impl FnMut() -> Option<u64>) -> Option<Ipv4Addr> {
    DNS.resolve(
        host,
        left,
        |id| {
            // SAFETY: opaque nonzero cookie, never dereferenced. A failed
            // trypost retains no callback. Both callback functions are static.
            unsafe { tcpip_try_callback(start, ptr::without_provenance_mut(id as usize)) == 0 }
        },
        // SAFETY: worker task, scheduler running. A sub-tick usleep
        // would spin in ROM on this target. Recheck time on wake.
        |_| unsafe { sys::vTaskDelay(1) },
    )
}

unsafe extern "C" fn start(ctx: *mut c_void) {
    let Some(name) = DNS.name(ctx.addr() as u32) else {
        return;
    };
    let mut addr = sys::ip_addr_t::default();
    // SAFETY: in lwIP core context. NUL-terminated private copy, output
    // lives through the call. dns_enqueue copies the name into its table.
    let rc = unsafe {
        sys::dns_gethostbyname_addrtype(
            name.as_ptr().cast(),
            &mut addr,
            Some(found),
            ctx,
            sys::LWIP_DNS_ADDRTYPE_IPV4 as _,
        )
    };
    if rc != sys::err_enum_t_ERR_INPROGRESS as sys::err_t {
        let result = if rc == 0 { Some(&addr) } else { None };
        finish(ctx, result);
    }
}

unsafe extern "C" fn found(
    _: *const core::ffi::c_char,
    addr: *const sys::ip_addr_t,
    ctx: *mut c_void,
) {
    // SAFETY: lwIP supplies null or an address valid for this callback.
    finish(ctx, unsafe { addr.as_ref() });
}

fn finish(ctx: *mut c_void, addr: Option<&sys::ip_addr_t>) {
    let ip = addr
        .filter(|a| a.type_ == sys::ESP_IPADDR_TYPE_V4 as u8)
        .map(|a| {
            // SAFETY: discriminant checked. Network bytes are in memory order.
            Ipv4Addr::from(unsafe { a.u_addr.ip4.addr }.to_ne_bytes())
        });
    DNS.finish(ctx.addr() as u32, ip);
}

#[cfg(not(feature = "f1-local"))]
pub(super) fn connect(
    ip: Ipv4Addr,
    port: u16,
    mut left: impl FnMut() -> Option<u64>,
) -> Option<TcpStream> {
    left()?;
    // SAFETY: IDF lwIP sockets are VFS file descriptors. Transfer ownership
    // immediately so every failure (including cancellation) closes once.
    let fd = unsafe {
        sys::lwip_socket(
            sys::AF_INET as _,
            sys::SOCK_STREAM as _,
            sys::IPPROTO_TCP as _,
        )
    };
    if fd < 0 {
        return None;
    }
    let stream = unsafe { TcpStream::from_raw_fd(fd) };
    stream.set_nonblocking(true).ok()?;
    let addr = sys::sockaddr_in {
        sin_len: size_of::<sys::sockaddr_in>() as _,
        sin_family: sys::AF_INET as _,
        sin_port: port.to_be(),
        sin_addr: sys::in_addr {
            s_addr: u32::from_ne_bytes(ip.octets()),
        },
        sin_zero: [0; 8],
    };
    left()?;
    // SAFETY: stream owns fd; lwIP copies the IPv4 endpoint on entry.
    let rc = unsafe {
        sys::lwip_connect(
            fd,
            ptr::from_ref(&addr).cast(),
            size_of::<sys::sockaddr_in>() as _,
        )
    };
    if rc != 0 {
        if io::Error::last_os_error().raw_os_error() != Some(sys::EINPROGRESS as i32) {
            return None;
        }
        if !connected(&mut left, |ms| {
            let mut p = sys::pollfd {
                fd,
                events: sys::POLLOUT as _,
                revents: 0,
            };
            // SAFETY: exactly one valid pollfd, positive bounded timeout.
            match unsafe { sys::lwip_poll(&mut p, 1, ms as i32) } {
                0 => Some(false),
                1 if p.revents == sys::POLLOUT as i16 => Some(true),
                _ => None,
            }
        }) {
            return None;
        }
        // POLLOUT can also signal failure. take_error reads SO_ERROR.
        if stream.take_error().ok()?.is_some() {
            return None;
        }
    }
    left()?;
    Some(stream)
}
