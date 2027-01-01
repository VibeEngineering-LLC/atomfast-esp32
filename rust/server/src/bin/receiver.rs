//! One HTTP/1.1 mTLS session per process. The storage supervisor connects
//! binary stdin/stdout to a dedicated authenticated idle PostgreSQL session.
//! Never expose the database stream to the network client.
#![forbid(unsafe_code)]
use atomfast_core::pg::{self, grant::Scope};
use atomfast_server::batches::{PgConnection, Session};
use rustls::{
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer},
    server::WebPkiClientVerifier,
    RootCertStore, ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    cell::RefCell,
    io::{self, BufReader, Read, Write},
    net::{SocketAddr, TcpListener},
    path::Path,
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;
fn id(s: &str) -> Result<[u8; 24]> {
    if s.len() != 48 || !s.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err("invalid identity");
    }
    let mut out = [0; 24];
    for (i, v) in out.iter_mut().enumerate() {
        *v = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| "invalid identity")?;
    }
    if out == [0; 24] {
        return Err("empty identity");
    }
    Ok(out)
}
fn number(s: &str) -> Result<u64> {
    s.parse().ok().filter(|v| *v > 0).ok_or("invalid number")
}

struct Database;
impl Read for Database {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        io::stdin().lock().read(b)
    }
}
impl Write for Database {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        io::stdout().lock().write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::stdout().lock().flush()
    }
}
fn prepare() -> io::Result<PgConnection<Database>> {
    let mut db = Database;
    let mut buf = [0; pg::EXTRA];
    let len = pg::prepare(&mut buf).ok_or(io::ErrorKind::InvalidData)?;
    db.write_all(&buf[..len])?;
    db.flush()?;
    let mut used = 0;
    loop {
        let n = db.read(&mut buf[used..])?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        used += n;
        if pg::prepared(&buf[..used]).map_err(|_| io::ErrorKind::InvalidData)? {
            return Ok(PgConnection::prepared(db));
        }
    }
}

// Keep one TLS state machine and one persistent input buffer.
struct Half<'a, T>(&'a RefCell<T>);
impl<T: Read> Read for Half<'_, T> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(b)
    }
}
impl<T: Write> Write for Half<'_, T> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.borrow_mut().flush()
    }
}

fn run(args: &[String], start: Instant, budget: Duration) -> Result<()> {
    let [_, address, authority, pki, target, g, binding, instance, area, lane, _] = args else {
        return Err("invalid receiver arguments");
    };
    let addr: SocketAddr = address.parse().map_err(|_| "invalid bind address")?;
    if authority.is_empty()
        || !authority
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
    {
        return Err("invalid authority");
    }
    let scope = Scope {
        target: id(target)?,
        generation: number(g)?,
        revision: number(binding)?,
        instance: id(instance)?,
        worker: match lane.as_str() {
            "0" => 0,
            "1" => 1,
            _ => return Err("invalid lane"),
        },
    };
    let area = if area == "-" { None } else { Some(id(area)?) };
    let dir = Path::new(pki);
    let cert = |name: &str| {
        CertificateDer::from_pem_file(dir.join(name)).map_err(|_| "missing certificate")
    };
    let mut roots = RootCertStore::empty();
    roots
        .add(cert("root.pem")?)
        .map_err(|_| "invalid trust root")?;
    let peer = cert("client.pem")?;
    let chain = CertificateDer::pem_file_iter(dir.join("server.pem"))
        .map_err(|_| "missing server chain")?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| "invalid server chain")?;
    let key =
        PrivateKeyDer::from_pem_file(dir.join("server.key")).map_err(|_| "invalid service key")?;
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut challenge = [0; 24];
    provider
        .secure_random
        .fill(&mut challenge)
        .map_err(|_| "random source unavailable")?;
    let verifier = WebPkiClientVerifier::builder_with_provider(roots.into(), provider.clone())
        .build()
        .map_err(|_| "invalid trust configuration")?;
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| "TLS configuration")?
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, key)
        .map_err(|_| "server identity")?;
    config.send_tls13_tickets = 0;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let mut tls = ServerConnection::new(config.into()).map_err(|_| "TLS unavailable")?;
    let listener = TcpListener::bind(addr).map_err(|_| "bind failed")?;
    eprintln!(
        "ready {}",
        listener.local_addr().map_err(|_| "listener address")?
    );
    let (mut socket, _) = listener.accept().map_err(|_| "accept failed")?;
    drop(listener);
    socket
        .set_nodelay(true)
        .map_err(|_| "socket configuration")?;
    while tls.is_handshaking() {
        tls.complete_io(&mut socket)
            .map_err(|_| "TLS handshake rejected")?;
    }
    if tls.peer_certificates().and_then(|chain| chain.first()) != Some(&peer) {
        return Err("peer mismatch");
    }
    let channel = RefCell::new(StreamOwned::new(tls, socket));
    let mut input = BufReader::new(Half(&channel));
    let mut output = Half(&channel);
    let lease = || {
        let elapsed = start.elapsed();
        (elapsed < budget).then_some(elapsed.as_micros() as u64)
    };
    let db = prepare().map_err(|_| "database unavailable")?;
    let session =
        Session::open(db, scope, area, challenge, lease).map_err(|_| "session unavailable")?;
    session
        .serve(&mut input, &mut output, authority)
        .map_err(|_| "stream failure")?;
    channel.borrow_mut().conn.send_close_notify();
    output.flush().map_err(|_| "close failure")
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    let ms = number(args.get(10).ok_or("missing deadline")?)?;
    let budget = Duration::from_millis(ms);
    let start = Instant::now();
    start.checked_add(budget).ok_or("invalid deadline")?;
    // Bound accept, handshake, partial requests and a stalled private pipe
    // together. The owner must reconcile unknown commits after any cutoff.
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if wait.recv_timeout(budget).is_err() {
            std::process::exit(124);
        }
    });
    let result = run(&args, start, budget);
    let _ = done.send(());
    result
}
