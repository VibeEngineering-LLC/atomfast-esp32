//! AF-08 operations 94 and 141. Persistence never starts a connection.
use crate::{
    config::Selection,
    discovery::Scanner,
    http::{Access, Method, Response, Writer},
    media::{Flash, Media},
    radio_task::Driver,
    runtime::Running,
    selection_record,
    settings::{self, Active, Error},
    wifi_record,
    wifi_request::Field,
};
use atomfast_core::afm::Page;
use core::fmt::Write;
use serde::{Deserialize, Deserializer};
const START: usize = wifi_record::END;
pub(crate) const END: usize = START + 216;
struct Input<T>(Option<T>);
impl<T> Default for Input<T> {
    fn default() -> Self {
        Self(None)
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Input<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(|v| Self(Some(v)))
    }
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Patch {
    mode: Input<u8>,
    port: Input<u16>,
    interval_s: Input<u16>,
    batch_max: Input<u16>,
    batch_bytes: Input<u16>,
    timeout_s: Input<u8>,
    scram_iter_max: Input<u32>,
    send_raw: Input<bool>,
    send_agg: Input<bool>,
    send_env: Input<bool>,
    send_event_source: Input<bool>,
    send_losses: Input<bool>,
    host: Input<Field<63>>,
    db: Input<Field<31>>,
    user: Input<Field<31>>,
    pass: Input<Field<63>>,
    clear_pass: Input<bool>,
}
// Match both settings revision and the binding state shown by the editor.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupRequest {
    #[serde(default)]
    bound: bool,
    setup: Destination,
    pass: Field<63>,
}
// A resume request cannot also change credentials or choose another host.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResumeRequest {
    resume: Destination,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Destination {
    generation: Field<20>,
    host: Field<63>,
    port: u16,
    db: Field<31>,
    user: Field<31>,
}
impl Destination {
    fn current(&self, generation: u64) -> bool {
        let rev = self.generation.get();
        if generation == 0 {
            return rev == b"0";
        }
        !rev.is_empty()
            && rev[0] != b'0'
            && rev.iter().all(u8::is_ascii_digit)
            && core::str::from_utf8(rev)
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                == Some(generation)
    }
    fn matches(&self, b: &[u8], generation: u64) -> bool {
        generation != 0
            && self.current(generation)
            && self.port == pair(b, 8)
            && text(&b[24..88]).is_some_and(|v| v.as_bytes() == self.host.get())
            && text(&b[88..120]).is_some_and(|v| v.as_bytes() == self.db.get())
            && text(&b[120..152]).is_some_and(|v| v.as_bytes() == self.user.get())
    }
}
fn complete(b: &[u8]) -> bool {
    b[24] != 0 && b[88] != 0 && b[120] != 0 && b[152] != 0
}
fn text(b: &[u8]) -> Option<&str> {
    let n = b.iter().position(|&v| v == 0)?;
    if b[n..].iter().any(|&x| x != 0) || !b[..n].iter().all(u8::is_ascii_graphic) {
        return None;
    }
    core::str::from_utf8(&b[..n]).ok()
}
fn pair(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn valid(b: &[u8]) -> bool {
    b.len() == 216
        && &b[..5] == b"AFPG\x01"
        && b[5] <= 2
        && b[6] <= 31
        && (b[6] & 16 == 0 || b[6] & 9 == 9)
        && (2..=30).contains(&b[7])
        && pair(b, 8) > 0
        && (10..=3600).contains(&pair(b, 10))
        && (10..=1000).contains(&pair(b, 12))
        && (4096..=32768).contains(&pair(b, 14))
        && (4096..=1_000_000).contains(&iterations(b))
        && b[20..24] == [0; 4]
        && text(&b[24..88]).is_some_and(|s| {
            s.bytes()
                .all(|x| x.is_ascii_alphanumeric() || b".-".contains(&x))
        })
        && text(&b[88..120]).is_some()
        && text(&b[120..152]).is_some()
        && text(&b[152..]).is_some()
}
fn iterations(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[16..20].try_into().unwrap())
}
fn defaults(b: &mut [u8]) {
    b.fill(0);
    b[..8].copy_from_slice(b"AFPG\x01\x00\x07\x08");
    for (chunk, n) in b[8..16].chunks_exact_mut(2).zip([5432u16, 60, 200, 32768]) {
        chunk.copy_from_slice(&n.to_le_bytes())
    }
    b[16..20].copy_from_slice(&100000u32.to_le_bytes());
    b[88..95].copy_from_slice(b"af_test");
}
fn replace<const N: usize>(dst: &mut [u8], src: Input<Field<N>>) -> Option<bool> {
    let Some(v) = src.0 else { return Some(false) };
    let b = v.get();
    if !b.iter().all(u8::is_ascii_graphic) {
        return None;
    }
    let changed = text(dst)?.as_bytes() != b;
    dst.fill(0);
    dst[..b.len()].copy_from_slice(b);
    Some(changed)
}
fn apply(b: &mut [u8], p: Patch) -> Option<()> {
    let port = p.port.0.unwrap_or(pair(b, 8));
    let moved = replace(&mut b[24..88], p.host)? || port != pair(b, 8);
    let moved = replace(&mut b[88..120], p.db)? || moved;
    let moved = replace(&mut b[120..152], p.user)? || moved;
    let clear = p.clear_pass.0.unwrap_or(false);
    if p.pass.0.as_ref().is_some_and(|s| !s.get().is_empty()) {
        if clear {
            return None;
        }
        replace(&mut b[152..], p.pass)?;
    } else if moved || clear {
        b[152..].fill(0);
    }
    b[5] = p.mode.0.unwrap_or(b[5]);
    b[7] = p.timeout_s.0.unwrap_or(b[7]);
    if moved {
        b[6] &= !24;
    }
    for (bit, x) in [p.send_raw, p.send_agg, p.send_env, p.send_event_source]
        .into_iter()
        .enumerate()
    {
        if let Some(value) = x.0 {
            b[6] = (b[6] & !(1 << bit)) | ((value as u8) << bit)
        }
    }
    // Loss snapshots include both streams. A later re-enable of a
    // prerequisite must never restore a previously revoked permission.
    if b[6] & 9 != 9 {
        b[6] &= !16;
    }
    if let Some(enabled) = p.send_losses.0 {
        b[6] = (b[6] & !16) | (u8::from(enabled) << 4);
    }
    for (i, v) in [Some(port), p.interval_s.0, p.batch_max.0, p.batch_bytes.0]
        .into_iter()
        .enumerate()
    {
        if let Some(n) = v {
            b[8 + i * 2..10 + i * 2].copy_from_slice(&n.to_le_bytes())
        }
    }
    if let Some(n) = p.scram_iter_max.0 {
        b[16..20].copy_from_slice(&n.to_le_bytes())
    }
    valid(b).then_some(())
}
fn quoted(w: &mut Writer<'_>, s: &str) -> core::fmt::Result {
    w.write_char('"')?;
    for c in s.chars() {
        if matches!(c, '\\' | '"') {
            w.write_char('\\')?
        }
        w.write_char(c)?
    }
    w.write_char('"')
}
fn render(b: &[u8], generation: u64, dst: &mut [u8]) -> Result<usize, core::fmt::Error> {
    let mut w = Writer { dst, used: 0 };
    write!(
        w,
        r#"{{"ok":true,"generation":"{generation}","mode":{},"host":"#,
        b[5]
    )?;
    quoted(&mut w, text(&b[24..88]).unwrap())?;
    write!(w, r#","port":{},"db":"#, pair(b, 8))?;
    quoted(&mut w, text(&b[88..120]).unwrap())?;
    w.write_str(r#","user":"#)?;
    quoted(&mut w, text(&b[120..152]).unwrap())?;
    write!(
        w,
        r#","interval_s":{},"batch_max":{},"batch_bytes":{},"timeout_s":{},"scram_iter_max":{},"send_raw":{},"send_agg":{},"send_env":{},"send_event_source":{},"send_losses":{},"rings_eff":{},"pg_pass_set":{}}}"#,
        pair(b, 10),
        pair(b, 12),
        pair(b, 14),
        b[7],
        iterations(b),
        b[6] & 1 != 0,
        b[6] & 2 != 0,
        b[6] & 4 != 0,
        b[6] & 8 != 0,
        b[6] & 16 != 0,
        b[6] & 1,
        b[152] != 0
    )?;
    Ok(w.used)
}
/// Validate a stored, nonempty M1 payload without upgrading or writing it.
pub(crate) fn stored(bytes: &[u8]) -> bool {
    matches!(bytes.len(), selection_record::SIZE | START | END)
        && selection_record::decode(bytes).is_some()
        && wifi_record::decode(bytes).is_some()
        && (bytes.len() != END || valid(&bytes[START..]))
}
fn load<F: Flash>(
    media: &mut Media<F>,
    before: Option<Active>,
    scratch: &mut [u8],
    page: &mut Page,
) -> Result<(), Error<F::Error>> {
    if scratch.len() < END {
        return Err(Error::Size);
    }
    if settings::load(media, page, Some(scratch))? != before {
        return Err(Error::Conflict);
    }
    let n = before.map_or(0, |a| a.len);
    if n == 0 {
        scratch[..START].copy_from_slice(&wifi_record::initial());
        if !selection_record::encode(
            scratch,
            Selection {
                revision: 0,
                device: None,
            },
            None,
        ) {
            return Err(Error::Invalid);
        }
    } else if n == selection_record::SIZE {
        scratch[n..START].copy_from_slice(&wifi_record::initial()[n..])
    } else if !matches!(n, START | END) || wifi_record::decode(&scratch[..n]).is_none() {
        return Err(Error::Invalid);
    }
    if n < END {
        defaults(&mut scratch[START..END])
    }
    if !valid(&scratch[START..END]) {
        return Err(Error::Invalid);
    }
    Ok(())
}
fn persist<F: Flash>(
    media: &mut Media<F>,
    before: Option<Active>,
    scratch: &mut [u8],
    page: &mut Page,
) -> Result<Active, Error<F::Error>> {
    let expected = before.map_or(0, |v| v.generation);
    let target = expected.checked_add(1).ok_or(Error::Exhausted)?;
    let bytes: &[u8; END] = (&scratch[..END]).try_into().unwrap();
    let result = settings::commit(media, expected, bytes, page);
    let mut check = [0; END];
    let after = settings::load(media, page, Some(&mut check)).map_err(|_| Error::Uncertain)?;
    let matches = check == *bytes;
    check.fill(0);
    if after == before {
        return Err(result.err().unwrap_or(Error::Uncertain));
    }
    after
        .filter(|v| v.generation == target && v.len == END && matches)
        .ok_or(Error::Uncertain)
}
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub fn pg_config<'o>(
        &mut self,
        method: Method,
        body: &[u8],
        access: Access,
        scratch: &mut [u8],
        page: &mut Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        let fail = |status, json: &'static [u8]| Response { status, json };
        let unavailable = || fail(503, br#"{"ok":false,"err":"not_ready"}"#);
        if !access.authorized {
            return fail(401, br#"{"error":"unauthorized"}"#);
        }
        if method == Method::Post && !access.command.csrf_verified {
            return fail(403, br#"{"error":"csrf"}"#);
        }
        let result = (|dst: &'o mut [u8]| {
            let before = self.active();
            if load(self.journal.settings_media(), before, scratch, page).is_err() {
                return unavailable();
            }
            let b = &mut scratch[START..END];
            if method == Method::Get {
                if !body.is_empty() {
                    return fail(400, br#"{"ok":false,"err":"bad_body"}"#);
                }
                return match render(b, before.map_or(0, |a| a.generation), dst) {
                    Ok(n) => Response {
                        status: 200,
                        json: &dst[..n],
                    },
                    Err(_) => fail(500, br#"{"ok":false,"err":"oom"}"#),
                };
            }
            let bad = || fail(400, br#"{"ok":false,"err":"bad_value"}"#);
            if body.iter().find(|x| !x.is_ascii_whitespace()) != Some(&b'{') {
                return bad();
            }
            let old: [u8; 216] = b.try_into().unwrap();
            if let Ok(patch) = serde_json::from_slice::<Patch>(body) {
                if apply(b, patch).is_none() {
                    return bad();
                }
            } else if let Ok(SetupRequest { setup, pass, bound }) =
                serde_json::from_slice::<SetupRequest>(body)
            {
                if self.grant_scope(0).is_some() != bound {
                    return fail(409, br#"{"ok":false,"err":"bound"}"#);
                }
                let generation = before.map_or(0, |v| v.generation);
                if !setup.current(generation) {
                    return fail(409, br#"{"ok":false,"err":"stale"}"#);
                }
                if pass.get().is_empty() && !setup.matches(b, generation) {
                    return fail(409, br#"{"ok":false,"err":"incomplete"}"#);
                }
                let patch = Patch {
                    mode: Input((!bound).then_some(2)),
                    send_raw: Input((!bound).then_some(true)),
                    host: Input(Some(setup.host)),
                    port: Input(Some(setup.port)),
                    db: Input(Some(setup.db)),
                    user: Input(Some(setup.user)),
                    pass: Input(Some(pass)),
                    ..Patch::default()
                };
                if apply(b, patch).is_none() {
                    return bad();
                }
                if !complete(b) {
                    return fail(409, br#"{"ok":false,"err":"incomplete"}"#);
                }
            } else if let Ok(request) = serde_json::from_slice::<ResumeRequest>(body) {
                if b[5] != 0
                    || !request
                        .resume
                        .matches(b, before.map_or(0, |a| a.generation))
                {
                    return fail(409, br#"{"ok":false,"err":"stale"}"#);
                }
                if !complete(b) || b[6] & 1 == 0 {
                    return fail(409, br#"{"ok":false,"err":"incomplete"}"#);
                }
                if self.grant_scope(0).is_none() {
                    return fail(409, br#"{"ok":false,"err":"unbound"}"#);
                }
                b[5] = 2;
            } else {
                return bad();
            }
            if b[6] & !old[6] & !25 != 0 {
                return fail(409, br#"{"ok":false,"err":"ring_off"}"#);
            }
            if b != old || before.is_none_or(|v| v.len != END) {
                if self.settings_guard(1).is_err() {
                    return fail(409, br#"{"ok":false,"err":"busy"}"#);
                }
                let result = persist(self.journal.settings_media(), before, scratch, page);
                if self.settings_result(result, scratch, page).is_err() {
                    return unavailable();
                }
            }
            fail(200, br#"{"ok":true,"persisted":true}"#)
        })(dst);
        scratch.fill(0);
        page.fill(0);
        result
    }
}

impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub(crate) fn pg_summary(
        &mut self,
        expected: Option<&Destination>,
        scratch: &mut [u8],
        page: &mut Page,
    ) -> Option<crate::pg_control::Summary> {
        let before = self.active();
        let bound = self.grant_scope(0).is_some();
        let result = load(self.journal.settings_media(), before, scratch, page)
            .ok()
            .map(|_| {
                let b = &scratch[START..END];
                let mut host = [0; 64];
                host.copy_from_slice(&b[24..88]);
                crate::pg_control::Summary {
                    bound,
                    matches: expected
                        .is_some_and(|e| e.matches(b, before.map_or(0, |v| v.generation))),
                    complete: complete(b) && b[6] & 1 != 0,
                    host,
                    mode: b[5],
                    user: b[120] != 0,
                    password: b[152] != 0,
                }
            });
        scratch.fill(0);
        page.fill(0);
        result
    }
}

#[cfg(target_os = "espidf")]
pub(crate) struct Endpoint {
    pub host: [u8; 64],
    pub port: u16,
    pub user: [u8; 32],
    pub db: [u8; 32],
    pub timeout: u8,
    pub period: u16,
    pub raw: bool,
    pub event_source: bool,
    pub losses: bool,
    pub rows: usize,
    pub bytes: usize,
}
#[cfg(target_os = "espidf")]
impl<D: Driver, S: Scanner, F: Flash> Running<'_, D, S, F> {
    pub(crate) fn probe_endpoint(
        &mut self,
        scratch: &mut [u8],
        page: &mut Page,
    ) -> Option<Endpoint> {
        let before = self.active();
        let output = load(self.journal.settings_media(), before, scratch, page)
            .ok()
            .and_then(|_| {
                let b = &scratch[START..END];
                if b[5] != 2 || !complete(b) {
                    return None;
                }
                Some(Endpoint {
                    host: b[24..88].try_into().ok()?,
                    port: pair(b, 8),
                    db: b[88..120].try_into().ok()?,
                    user: b[120..152].try_into().ok()?,
                    timeout: b[7],
                    period: pair(b, 10),
                    raw: b[6] & 1 != 0,
                    event_source: b[6] & 8 != 0,
                    losses: b[6] & 25 == 25,
                    rows: usize::from(pair(b, 12)),
                    bytes: usize::from(pair(b, 14)),
                })
            });
        scratch.fill(0);
        page.fill(0);
        output
    }
}
