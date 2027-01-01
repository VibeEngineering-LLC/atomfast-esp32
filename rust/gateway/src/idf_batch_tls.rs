//! Mutual TLS for PostgreSQL and HTTP delivery. The network worker owns a dedicated
//! already connected socket. No DNS, connect or blocking waits in the BLE loop.
use crate::batch_socket::Duplex;
use core::{
    ffi::{c_void, CStr},
    ptr::{self, addr_of_mut, NonNull},
};
use esp_idf_sys as m;
use std::{
    alloc::{alloc_zeroed, dealloc, Layout},
    io::{self, Read, Write},
    net::TcpStream,
};

pub struct Identity<'a, 'der> {
    pub ca_der: &'der [u8],
    pub client_der: &'der [u8],
    pub key_der: &'der [u8],
    pub dns: &'a CStr,
    pub authority: &'a str,
}
use crate::tls_window::{Date, Window};
fn date(t: &m::mbedtls_x509_time) -> Date {
    [t.year, t.mon, t.day, t.hour, t.min, t.sec]
}
fn utc(seconds: i64) -> Option<Date> {
    // SAFETY: gmtime_r initializes the output on success.
    let mut tm = core::mem::MaybeUninit::uninit();
    let t = unsafe { m::gmtime_r(&seconds, tm.as_mut_ptr()).as_ref() }?;
    Some([
        t.tm_year.checked_add(1900)?,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec,
    ])
}
// SAFETY: the config owns a stable Window for the lifetime of the callback.
// Add errors only. Never override a library verification failure.
unsafe extern "C" fn verify(
    ctx: *mut c_void,
    crt: *mut m::mbedtls_x509_crt,
    depth: i32,
    flags: *mut u32,
) -> i32 {
    let (w, c, f) = unsafe { (&mut *ctx.cast::<Window>(), &*crt, &mut *flags) };
    *f = w.observe(
        depth,
        date(&c.valid_from),
        date(&c.valid_to),
        *f,
        m::MBEDTLS_X509_BADCERT_FUTURE,
        m::MBEDTLS_X509_BADCERT_EXPIRED,
    );
    0
}
fn bio(r: io::Result<usize>, wait: i32) -> i32 {
    match r {
        Ok(n) => i32::try_from(n).unwrap_or(m::MBEDTLS_ERR_SSL_INTERNAL_ERROR),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            wait
        }
        _ => m::MBEDTLS_ERR_SSL_INTERNAL_ERROR,
    }
}
// SAFETY: Mbed TLS calls these synchronously with a live socket and a
// buffer valid for the supplied length. The socket never moves in State.
unsafe extern "C" fn send(ctx: *mut c_void, p: *const u8, n: usize) -> i32 {
    if n == 0 {
        return 0;
    }
    let (s, b) = unsafe {
        (
            &mut *ctx.cast::<TcpStream>(),
            core::slice::from_raw_parts(p, n),
        )
    };
    bio(s.write(b), m::MBEDTLS_ERR_SSL_WANT_WRITE)
}
unsafe extern "C" fn recv(ctx: *mut c_void, p: *mut u8, n: usize) -> i32 {
    if n == 0 {
        return 0;
    }
    let (s, b) = unsafe {
        (
            &mut *ctx.cast::<TcpStream>(),
            core::slice::from_raw_parts_mut(p, n),
        )
    };
    bio(s.read(b), m::MBEDTLS_ERR_SSL_WANT_READ)
}
struct State {
    socket: TcpStream,
    window: Window,
    ssl: m::mbedtls_ssl_context,
    config: m::mbedtls_ssl_config,
    ca: m::mbedtls_x509_crt,
    client: m::mbedtls_x509_crt,
    key: m::mbedtls_pk_context,
    entropy: m::mbedtls_entropy_context,
    rng: m::mbedtls_ctr_drbg_context,
    write: [u8; 2048],
    waiting: usize,
}
struct Owner(NonNull<State>);
impl Drop for Owner {
    fn drop(&mut self) {
        let p = self.0.as_ptr();
        // SAFETY: Owner exists only after every init. Free references before
        // their backing objects, then close the socket and release the allocation.
        unsafe {
            m::mbedtls_ssl_free(addr_of_mut!((*p).ssl));
            m::mbedtls_ssl_config_free(addr_of_mut!((*p).config));
            m::mbedtls_pk_free(addr_of_mut!((*p).key));
            m::mbedtls_x509_crt_free(addr_of_mut!((*p).client));
            m::mbedtls_x509_crt_free(addr_of_mut!((*p).ca));
            m::mbedtls_ctr_drbg_free(addr_of_mut!((*p).rng));
            m::mbedtls_entropy_free(addr_of_mut!((*p).entropy));
            ptr::drop_in_place(addr_of_mut!((*p).socket));
            dealloc(p.cast(), Layout::new::<State>());
        }
    }
}
pub struct Opening<'a> {
    owner: Owner,
    host: &'a str,
    until: u64,
}
pub struct Verified<'a>(Opening<'a>);
fn now() -> Option<u64> {
    // SAFETY: the network worker starts after SDK timer initialization.
    u64::try_from(unsafe { m::esp_timer_get_time() }).ok()
}
impl<'a> Opening<'a> {
    /// Caller supplies trusted lower/upper UTC seconds covering the whole
    /// session through the absolute monotonic deadline (microseconds).
    pub fn begin(
        socket: TcpStream,
        id: Identity<'a, '_>,
        bounds: Option<(i64, i64)>,
        until: u64,
    ) -> Option<Self> {
        let (lo, hi) = bounds?;
        let left = until.checked_sub(now()?)?;
        let host = id.dns.to_str().ok()?;
        if left == 0
            || lo <= 0
            || hi.checked_sub(lo)? < i64::try_from(left.div_ceil(1_000_000)).ok()?
            || !crate::batch_socket::matches_peer(
                host,
                id.authority,
                socket.peer_addr().ok()?.port(),
            )
            || id.key_der.is_empty()
            || id.ca_der.is_empty()
            || id.client_der.is_empty()
        {
            return None;
        }
        let window = Window::new(utc(lo)?, utc(hi)?)?;
        socket.set_nonblocking(true).ok()?;
        // SAFETY: one stable heap allocation. Initialize fields in place
        // before exposing pointers. Zeroed counters and byte array are valid.
        // The DER parsers copy their inputs. The SDK copies the DNS name.
        unsafe {
            let raw = NonNull::new(alloc_zeroed(Layout::new::<State>()).cast::<State>())?;
            let p = raw.as_ptr();
            addr_of_mut!((*p).socket).write(socket);
            addr_of_mut!((*p).window).write(window);
            let ssl = addr_of_mut!((*p).ssl);
            let cfg = addr_of_mut!((*p).config);
            let ca = addr_of_mut!((*p).ca);
            let cert = addr_of_mut!((*p).client);
            let key = addr_of_mut!((*p).key);
            let rng = addr_of_mut!((*p).rng);
            let entropy = addr_of_mut!((*p).entropy);
            m::mbedtls_ssl_init(ssl);
            m::mbedtls_ssl_config_init(cfg);
            m::mbedtls_x509_crt_init(ca);
            m::mbedtls_x509_crt_init(cert);
            m::mbedtls_pk_init(key);
            m::mbedtls_entropy_init(entropy);
            m::mbedtls_ctr_drbg_init(rng);
            let owner = Owner(raw);
            let random: m::mbedtls_f_rng_t = Some(m::mbedtls_ctr_drbg_random);
            if m::mbedtls_ctr_drbg_seed(
                rng,
                Some(m::mbedtls_entropy_func),
                entropy.cast(),
                ptr::null(),
                0,
            ) != 0
                || m::mbedtls_x509_crt_parse_der(ca, id.ca_der.as_ptr(), id.ca_der.len()) != 0
                || m::mbedtls_x509_crt_parse_der(cert, id.client_der.as_ptr(), id.client_der.len())
                    != 0
                || !(*p)
                    .window
                    .covers(date(&(*cert).valid_from), date(&(*cert).valid_to))
                || m::mbedtls_pk_parse_key(
                    key,
                    id.key_der.as_ptr(),
                    id.key_der.len(),
                    ptr::null(),
                    0,
                    random,
                    rng.cast(),
                ) != 0
                || m::mbedtls_pk_check_pair(addr_of_mut!((*cert).pk), key, random, rng.cast()) != 0
                || m::mbedtls_ssl_config_defaults(
                    cfg,
                    m::MBEDTLS_SSL_IS_CLIENT as _,
                    m::MBEDTLS_SSL_TRANSPORT_STREAM as _,
                    m::MBEDTLS_SSL_PRESET_DEFAULT as _,
                ) != 0
            {
                return None;
            }
            m::mbedtls_ssl_conf_rng(cfg, random, rng.cast());
            m::mbedtls_ssl_conf_authmode(cfg, m::MBEDTLS_SSL_VERIFY_REQUIRED as _);
            m::mbedtls_ssl_conf_ca_chain(cfg, ca, ptr::null_mut());
            m::mbedtls_ssl_conf_verify(cfg, Some(verify), addr_of_mut!((*p).window).cast());
            if m::mbedtls_ssl_conf_own_cert(cfg, cert, key) != 0
                || m::mbedtls_ssl_setup(ssl, cfg) != 0
                || m::mbedtls_ssl_set_hostname(ssl, id.dns.as_ptr()) != 0
            {
                return None;
            }
            m::mbedtls_ssl_set_bio(
                ssl,
                addr_of_mut!((*p).socket).cast(),
                Some(send),
                Some(recv),
                None,
            );
            Some(Self {
                owner,
                host: id.authority,
                until,
            })
        }
    }
    pub fn poll(self) -> Result<Verified<'a>, Option<Self>> {
        if !now().is_some_and(|t| t < self.until) {
            return Err(None);
        }
        let p = self.owner.0.as_ptr();
        // SAFETY: exclusive ownership through the handshake and verification.
        unsafe {
            let ssl = addr_of_mut!((*p).ssl);
            match m::mbedtls_ssl_handshake(ssl) {
                m::MBEDTLS_ERR_SSL_WANT_READ | m::MBEDTLS_ERR_SSL_WANT_WRITE => Err(Some(self)),
                0 if (*p).window.accepted(m::mbedtls_ssl_get_verify_result(ssl))
                    && now().is_some_and(|t| t < self.until) =>
                {
                    Ok(Verified(self))
                }
                _ => Err(None),
            }
        }
    }
}

impl Verified<'_> {
    fn open(&self) -> io::Result<*mut State> {
        if now().is_some_and(|t| t < self.0.until) {
            Ok(self.0.owner.0.as_ptr())
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    fn result(&mut self, n: i32) -> io::Result<usize> {
        match n {
            m::MBEDTLS_ERR_SSL_WANT_READ | m::MBEDTLS_ERR_SSL_WANT_WRITE => {
                Err(io::ErrorKind::WouldBlock.into())
            }
            n if n > 0 => Ok(n as usize),
            _ => {
                self.0.until = 0;
                Err(io::ErrorKind::ConnectionAborted.into())
            }
        }
    }
}
impl Read for Verified<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let p = self.open()?;
        // SAFETY: exclusive context, no outstanding write, writable slice.
        unsafe {
            if (*p).waiting != 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            self.result(m::mbedtls_ssl_read(
                addr_of_mut!((*p).ssl),
                b.as_mut_ptr(),
                b.len(),
            ))
        }
    }
}
impl Write for Verified<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        let p = self.open()?;
        // SAFETY: disjoint fixed staging area. WANT_READ/WRITE requires
        // identical pointer, contents and length on every retry.
        unsafe {
            let stage = &mut (*p).write;
            let Some(n) = crate::batch_socket::stage_write(stage, &mut (*p).waiting, b) else {
                self.0.until = 0;
                return Err(io::ErrorKind::InvalidInput.into());
            };
            let len = self.result(m::mbedtls_ssl_write(
                addr_of_mut!((*p).ssl),
                stage.as_ptr(),
                n,
            ))?;
            (*p).waiting = 0;
            Ok(len)
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        let p = self.open()?;
        // SAFETY: the sole owner reads the pending byte count.
        if unsafe { (*p).waiting } == 0 {
            Ok(())
        } else {
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
}
impl Duplex for Verified<'_> {
    fn authority(&self) -> Option<&str> {
        Some(self.0.host)
    }
    fn nonblocking(&mut self) -> io::Result<()> {
        self.open().map(|_| ())
    }
}
