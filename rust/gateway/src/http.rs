//! Transport-independent handlers. The server supplies verified access and
//! CSRF decisions and invokes this only on the serialized runtime owner.
use crate::{
    discovery::{Context, Scanner},
    media::Flash,
    radio_task::Driver,
    runtime::Running,
};
use atomfast_core::ledger::{Reading, STALE_US};
use core::fmt::{self, Write};

pub(crate) struct Ble {
    pub peer: Option<crate::gatt::Peer>,
    pub connected: bool,
    pub received: u64,
    pub rejected: u64,
    pub last: Option<Reading>,
    pub current: bool,
}
#[derive(Clone, Copy)]
pub struct System {
    pub wifi_connected: bool,
    pub setup_active: bool,
    pub setup_closing: bool,
    pub ble_ready: bool,
    pub session: u64,
    pub boot_count: u64,
    pub fs_mounted: bool,
    pub fs_mount_failed: bool,
    pub fs_mount_err: i32,
}
#[derive(Clone, Copy)]
pub struct Access {
    pub authorized: bool,
    pub command: Context,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}
#[derive(Debug)]
pub struct Response<'a> {
    pub status: u16,
    pub json: &'a [u8],
}
fn fixed(status: u16, json: &'static [u8]) -> Response<'static> {
    Response { status, json }
}
fn oom() -> Response<'static> {
    fixed(503, br#"{"ok":false,"err":"oom"}"#)
}
pub(crate) struct Writer<'a> {
    pub(crate) dst: &'a mut [u8],
    pub(crate) used: usize,
}
impl Write for Writer<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.used.checked_add(s.len()).ok_or(fmt::Error)?;
        self.dst
            .get_mut(self.used..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.used = end;
        Ok(())
    }
}
fn status(
    out: &mut impl Write,
    now: u64,
    sys: System,
    b: Ble,
    wall: crate::wall::Wall,
    #[cfg(feature = "f1")] wifi_rev: u64,
) -> fmt::Result {
    let stale = match b.last {
        None => false,
        Some(r) => !b.current || now.checked_sub(r.at_us).ok_or(fmt::Error)? >= STALE_US,
    };
    write!(
        out,
        r#"{{"wifi_connected":{},"setup_active":{},"setup_closing":{},"ble_ready":{},"ble_connected":{},"ble_rx_total":{},"ble_bad_total":{},"ble_stale":{},"ble_last_rec":"#,
        sys.wifi_connected,
        sys.setup_active,
        sys.setup_closing,
        sys.ble_ready,
        b.connected,
        b.received,
        b.rejected,
        stale
    )?;
    crate::status_json::last(out, now, b.last)?;
    #[cfg(feature = "f1")]
    write!(out, r#","wifi_rev":"{wifi_rev}""#)?;
    // Task::latest filters both the committed device and selection revision.
    write!(
        out,
        r#","bound":{},"sample_matches":{},"target":"#,
        b.peer.is_some(),
        b.last.is_some()
    )?;
    if let Some(peer) = b.peer {
        let a = peer.address;
        write!(out, r#""{:02X}:{:02X}:**:**:**:{:02X}""#, a[0], a[1], a[5])?;
    } else {
        out.write_str("null")?
    }
    out.write_str(",")?;
    wall.fields(now, out)?;
    out.write_str(",")?;
    crate::memory::fields(out, now)?;
    write!(
        out,
        r#","uptime_s":{},"boot_count":{},"session":{},"fs_mounted":{},"fs_mount_failed":{},"fs_mount_err":{}}}"#,
        now / 1_000_000,
        sys.boot_count,
        sys.session,
        sys.fs_mounted,
        sys.fs_mount_failed,
        sys.fs_mount_err
    )
}
pub(crate) fn render_loss_block(
    dst: &mut [u8],
    volume: [u8; 24],
    boot: u64,
    i: usize,
    t: crate::afm_store::loss_store::Totals,
    rows: impl Iterator<Item = atomfast_core::loss::Interval>,
) -> Response<'_> {
    let mut w = Writer { dst, used: 0 };
    let render = (|| -> fmt::Result {
        w.write_str(r#"{"volume":""#)?;
        for b in volume {
            write!(w, "{b:02x}")?
        }
        write!(
            w,
            r#"","boot":"{boot}","page":{i},"count":{},"last":"{}","raw":"{}","environment":"{}","events":"{}","raw_without_detail":"{}","events_without_detail":"{}","rows":["#,
            t.count(),
            t.last_id,
            t.lost - t.environment,
            t.environment,
            t.events,
            t.without_detail,
            t.events_without_detail
        )?;
        for (j, v) in rows.enumerate() {
            if j > 0 {
                w.write_str(",")?
            }
            write!(
                w,
                r#"{{"id":"{}","stream":{},"boot":"{}","mono_us":"{}","seq":"{}","version":{}}}"#,
                v.id(),
                v.stream,
                v.boot,
                v.start_us,
                v.first,
                v.version
            )?;
        }
        w.write_str("]}")
    })();
    if render.is_err() {
        return oom();
    }
    let len = w.used;
    Response {
        status: 200,
        json: &dst[..len],
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn loss_details<'o>(
        &mut self,
        query: &str,
        access: Access,
        d: &mut crate::afm_store::Descriptor,
        p: &mut atomfast_core::afm::Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        let bad = || fixed(400, br#"{"error":"page"}"#);
        let Ok(i) = query.parse::<usize>() else {
            return bad();
        };
        if i >= crate::afm_store::loss_store::PAGES
            || !query.as_bytes()[0].is_ascii_digit()
            || (query.len() > 1 && query.starts_with('0'))
        {
            return bad();
        }
        let boot = self.boot();
        let volume = self.journal.instance();
        let (t, rows) = match self.journal.loss_block(i, d, p) {
            Ok(Some(v)) => v,
            Ok(None) => return bad(),
            Err(_) => return fixed(503, br#"{"error":"storage"}"#),
        };
        render_loss_block(dst, volume, boot, i, t, rows)
    }

    pub fn loss_summary<'o>(
        &mut self,
        access: Access,
        d: &mut crate::afm_store::Descriptor,
        p: &mut atomfast_core::afm::Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        let Some(t) = self.journal.loss_totals(d, p) else {
            return fixed(503, br#"{"error":"storage"}"#);
        };
        let mut w = Writer { dst, used: 0 };
        if write!(
            w,
            r#"{{"raw":"{}","events":"{}","raw_without_detail":"{}","events_without_detail":"{}""#,
            t.lost - t.environment,
            t.events,
            t.without_detail,
            t.events_without_detail
        )
        .is_err()
            || (t.environment != 0 && write!(w, r#","environment":"{}""#, t.environment).is_err())
            || w.write_char('}').is_err()
        {
            return oom();
        }
        let len = w.used;
        Response {
            status: 200,
            json: &dst[..len],
        }
    }

    pub fn time_post<'o>(
        &mut self,
        now: u64,
        body: &[u8],
        access: Access,
        d: &mut crate::afm_store::Descriptor,
        p: &mut atomfast_core::afm::Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        if !access.command.csrf_verified {
            return fixed(403, br#"{"error":"csrf"}"#);
        }
        let Some(req) = crate::time_request::parse(body) else {
            return fixed(400, br#"{"error":"bad_time"}"#);
        };
        let mut w = Writer { dst, used: 0 };
        let mut next = self.wall();
        if next.set(now, req, &mut w).is_err() {
            return oom();
        }
        if self.install_wall(next, d, p).is_err() {
            return fixed(503, br#"{"error":"storage"}"#);
        }
        let n = w.used;
        Response {
            status: 200,
            json: &dst[..n],
        }
    }
    pub fn time_log<'o>(
        &mut self,
        access: Access,
        d: &mut crate::afm_store::Descriptor,
        p: &mut atomfast_core::afm::Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        if self.wall_log(d, p).is_err() {
            return fixed(503, br#"{"error":"storage"}"#);
        }
        let mut w = Writer { dst, used: 0 };
        let mut render = || -> fmt::Result {
            write!(
                w,
                r#"{{"dropped":{},"changes":["#,
                crate::wall_page::dropped(p)
            )?;
            for (i, c) in crate::wall_page::rows(p).enumerate() {
                if i != 0 {
                    w.write_str(",")?;
                }
                let source = match c.source {
                    1 => "browser",
                    2 => "manual",
                    3 => "ntp",
                    _ => return Err(fmt::Error),
                };
                write!(
                    w,
                    r#"{{"boot":{},"revision":{},"mono_us":{},"utc_us":{},"source":"{}"}}"#,
                    c.boot, c.revision, c.mono, c.utc, source
                )?;
            }
            w.write_str("]}")
        };
        if render().is_err() {
            return oom();
        }
        let n = w.used;
        Response {
            status: 200,
            json: &dst[..n],
        }
    }
    /// Dispatch an exact path, without query decoding. Never send a truncated
    /// JSON response, and do not execute a command without room for its reply.
    pub fn http<'o>(
        &mut self,
        now: u64,
        method: Method,
        path: &str,
        body: &[u8],
        access: Access,
        system: System,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        if method == Method::Get && !body.is_empty() {
            return fixed(400, br#"{"error":"bad_body"}"#);
        }
        let unavailable = || fixed(503, br#"{"error":"not_ready"}"#);
        match (method, path) {
            (Method::Get, "/api/status") => {
                let Some(sample) = self.ble_snapshot(now) else {
                    return unavailable();
                };
                let mut writer = Writer { dst, used: 0 };
                if status(
                    &mut writer,
                    now,
                    system,
                    sample,
                    self.wall(),
                    #[cfg(feature = "f1")]
                    self.active().map_or(0, |a| a.generation),
                )
                .is_err()
                {
                    return oom();
                }
                let len = writer.used;
                Response {
                    status: 200,
                    json: &dst[..len],
                }
            }
            (Method::Get, "/api/ble/cands") => {
                let Some(len) = self.candidates(now, dst) else {
                    return unavailable();
                };
                Response {
                    status: 200,
                    json: &dst[..len],
                }
            }
            (
                Method::Post,
                "/api/ble/manual" | "/api/ble/select" | "/api/ble/rescan" | "/api/ble/cancel"
                | "/api/ble/forget",
            ) => {
                if !access.command.csrf_verified {
                    return fixed(403, br#"{"error":"csrf"}"#);
                }
                if dst.len() < 64 {
                    return oom();
                }
                let r = self.post(now, path, body, access.command);
                let n = r.body().len();
                dst[..n].copy_from_slice(r.body());
                Response {
                    status: r.status,
                    json: &dst[..n],
                }
            }
            _ => fixed(404, br#"{"error":"not_found"}"#),
        }
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    /// Called only for POST. Changed settings require a controlled restart
    /// after draining the response and completing all storage handoffs.
    pub fn station_post(
        &mut self,
        path: &str,
        body: &[u8],
        access: Access,
        scratch: &mut [u8],
        page: &mut atomfast_core::afm::Page,
    ) -> Response<'static> {
        use crate::{settings::Error, wifi_record::Change};
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        if !access.command.csrf_verified {
            return fixed(403, br#"{"error":"csrf"}"#);
        }
        let request;
        let change = match path {
            "/api/connect" => {
                request = crate::wifi_request::parse(body);
                let Some(ref req) = request else {
                    return fixed(400, br#"{"error":"bad_network"}"#);
                };
                Change::Connect(req.credentials())
            }
            "/api/wifi/reset" if body.is_empty() => Change::Reset,
            "/api/wifi/reset" => return fixed(400, br#"{"error":"bad_body"}"#),
            _ => return fixed(404, br#"{"error":"not_found"}"#),
        };
        #[cfg(feature = "f1")]
        if let Change::Connect(ref proposed) = change {
            let same = self
                .station(scratch, page)
                .map(|saved| saved.matches_station(proposed));
            scratch.fill(0);
            page.fill(0);
            match same {
                Ok(true) => return fixed(200, br#"{"ok":true,"changed":false}"#),
                Ok(_) => (),
                Err(_) => return fixed(503, br#"{"error":"recovery"}"#),
            }
        }
        match self.change_station(change, scratch, page) {
            Ok(_) => fixed(200, br#"{"ok":true}"#),
            Err(Error::CatalogFull) => fixed(409, br#"{"error":"catalog_full"}"#),
            Err(Error::Conflict) => fixed(409, br#"{"error":"busy"}"#),
            Err(Error::Uncertain) => fixed(503, br#"{"error":"recovery"}"#),
            Err(_) => fixed(503, br#"{"error":"storage"}"#),
        }
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn measurement_post<'o>(
        &mut self,
        now: u64,
        path: &str,
        body: &[u8],
        access: Access,
        d: &mut crate::afm_store::Descriptor,
        m: &mut atomfast_core::afm::Page,
        p: &mut atomfast_core::afm::Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        use crate::runtime::MeasureError;
        if !access.authorized {
            return fixed(401, br#"{"error":"unauthorized"}"#);
        }
        if !access.command.csrf_verified {
            return fixed(403, br#"{"error":"csrf"}"#);
        }
        if dst.len() < 64 {
            return oom();
        }
        let Some(cmd) = crate::measure_request::parse(path, body) else {
            return fixed(400, br#"{"error":"bad_value"}"#);
        };
        match self.measure_command(now, cmd, d, m, p) {
            Ok(id) => {
                let mut out = Writer { dst, used: 0 };
                if write!(out, r#"{{"ok":true,"id":{id}}}"#).is_err() {
                    return oom();
                }
                let len = out.used;
                Response {
                    status: 200,
                    json: &dst[..len],
                }
            }
            Err(MeasureError::Busy) => fixed(409, br#"{"error":"busy"}"#),
            Err(MeasureError::State) => fixed(409, br#"{"error":"bad_state"}"#),
            Err(MeasureError::Source) => fixed(409, br#"{"error":"no_source"}"#),
            Err(MeasureError::Clock) => fixed(409, br#"{"error":"time_not_synced"}"#),
            Err(MeasureError::Space) => fixed(409, br#"{"error":"journal_full"}"#),
            Err(MeasureError::Storage(_)) => fixed(503, br#"{"error":"storage"}"#),
        }
    }
}
