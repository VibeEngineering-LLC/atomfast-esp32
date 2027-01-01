//! One non-reentrant F02 exchange. No persistent service intent, no retries.
//! The protected PC journal owns operation ordering across resets.
use atomfast_core::afm::Page;
#[cfg(any(af_f1_stage_writer, test))]
use atomfast_gateway::afm_store::DESCRIPTOR;
use atomfast_gateway::{
    media::{Flash, Media, Region, PAGE},
    update::{log, otadata, Image, Journal, Phase, Slot},
    volume::{decode, encode, Volume},
};
use sha2::{Digest, Sha256};

#[cfg(target_os = "espidf")]
pub(super) mod board;
#[cfg(test)]
mod tests;
mod wire;

type Hash = [u8; 32];
type Frame = [u8; 256];
type Board = [u8; 6];
type Pair = [Page; 2];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Boot {
    #[default]
    Blank,
    Selected,
    Accepted,
}

trait Link: log::Pages {
    // No target writes until the complete installation chain is qualified.
    const WRITES: bool = false;
    fn work(&self) -> Image;
    /// Static S1, service slot, W and NVS.
    fn guard(&mut self, scratch: &mut Page) -> Option<Board>;
    fn nonce(&mut self) -> Option<Hash>;
    fn fresh(&mut self) -> Option<Volume>;
    fn send(&mut self, bytes: &[u8]) -> Option<()>;
    fn receive(&mut self, bytes: &mut [u8]) -> Option<()>;
    fn boundary(&mut self) -> bool;
}

fn allowed(board: Board, v: Volume) -> bool {
    v.board == board
        && v.accounting_area.is_some()
        && v.binding.target == [0; 24]
        && v.binding.database_generation == 0
        && v.binding.revision == 1
}
fn canonical(board: Board, bank: usize, data: &Page, scratch: &mut Page) -> Option<Volume> {
    let v = decode(bank as u8, data)?;
    (allowed(board, v) && encode(v, bank as u8, scratch) && scratch == data).then_some(v)
}
fn plan(board: Board, v: Volume, pages: &mut Pair) -> Option<[Hash; 2]> {
    if !allowed(board, v) {
        return None;
    }
    for (i, p) in pages.iter_mut().enumerate() {
        if !encode(v, i as u8, p) || decode(i as u8, p) != Some(v) {
            return None;
        }
    }
    Some([
        Sha256::digest(&pages[0]).into(),
        Sha256::digest(&pages[1]).into(),
    ])
}

#[derive(Default, PartialEq, Eq)]
struct Snapshot {
    board: Board,
    digest: Hash,
    banks: [Hash; 2],
    volume: Option<Volume>,
    mask: u8,
    root: bool,
    boot: Boot,
}
impl Snapshot {
    fn reply(&self, mut f: Frame) -> Frame {
        f[64..70].copy_from_slice(&self.board);
        f[70] = self.mask;
        f[71] = 0;
        f[168..200].copy_from_slice(&self.digest);
        f[200..].fill(0);
        f[201] = 5;
        f[203] = u8::from(self.boot != Boot::Blank);
        f[204] = u8::from(self.boot == Boot::Accepted);
        f[202] = if self.root {
            3
        } else {
            self.mask.count_ones() as u8
        };
        f
    }
    fn inspect<F: Flash>(
        media: &mut Media<F>,
        link: &mut impl Link,
        [p, q]: &mut Pair,
    ) -> Option<Self> {
        use Region::*;
        let mut s = Self {
            board: link.guard(p)?,
            boot: first_boot_state(link, link.work(), p)?,
            ..Default::default()
        };
        let mut hash = Sha256::new();
        for (_, r, off) in atomfast_gateway::f1_baseline::sectors() {
            media.read(r, off, p).ok()?;
            hash.update(&p[..]);
            if p.iter().all(|&x| x == 255) {
                continue;
            }
            match (r, off as usize / PAGE) {
                (Protected, 2) => s.root = true,
                (Protected, id @ (70 | 102)) => {
                    let bank = usize::from(id == 102);
                    let v = canonical(s.board, bank, p, q)?;
                    if bank == 1 && s.volume != Some(v) {
                        return None;
                    }
                    s.banks[bank] = Sha256::digest(&p[..]).into();
                    s.mask |= 1 << bank;
                    s.volume = Some(v);
                }
                _ => return None,
            }
        }
        if s.root {
            if s.mask != 3 {
                return None;
            }
            s.volume?.verify_initial(media, q, p).ok()?;
        }
        if !s.root && s.boot != Boot::Blank {
            return None;
        }
        s.digest = hash.finalize().into();
        Some(s)
    }
}
fn name(f: &mut Frame, cmd: &[u8]) {
    f[..16].fill(0);
    f[..cmd.len()].copy_from_slice(cmd);
}
fn hashes(f: &mut Frame, h: [Hash; 2]) {
    f[104..136].copy_from_slice(&h[0]);
    f[136..168].copy_from_slice(&h[1]);
}
fn unknown(link: &mut impl Link, mut f: Frame) -> Option<()> {
    f[70..].fill(0);
    f[200] = 2;
    link.send(&f)?;
    None
}
fn reject(link: &mut impl Link, s: &Snapshot, f: Frame) -> Option<()> {
    let mut out = s.reply(f);
    hashes(&mut out, s.banks);
    out[200] = 1;
    link.send(&out)?;
    None
}
fn prepared(link: &mut impl Link, s: &Snapshot, h: &Frame, [p, q]: &mut Pair) -> Option<Volume> {
    let mut first = None;
    for i in 0..2 {
        link.receive(p)?;
        let k = 104 + i * 32;
        if Sha256::digest(&p[..])[..] != h[k..k + 32] {
            return None;
        }
        let v = canonical(s.board, i, p, q)?;
        if i == 1 && first != Some(v) || s.volume.is_some_and(|x| x != v) {
            return None;
        }
        first = Some(v);
    }
    p.fill(0);
    q.fill(0);
    first.filter(|_| link.boundary())
}

fn attempt<F: Flash, L: Link>(media: &mut Media<F>, link: &mut L, pages: &mut Pair) -> Option<()> {
    let mut hello = [0; 256];
    name(&mut hello, b"hello-v1");
    let Some(s) = Snapshot::inspect(media, link, pages) else {
        return unknown(link, hello);
    };
    let Some(token) = link.nonce().filter(|v| *v != [0; 32] && *v != [255; 32]) else {
        return unknown(link, hello);
    };
    hello[32..64].copy_from_slice(&token);
    hashes(&mut hello, s.banks);
    hello = s.reply(hello);
    link.send(&hello)?;
    let mut req = [0; 256];
    link.receive(&mut req)?;
    let mut expected = hello;
    expected[200..].fill(0);
    name(&mut expected, b"bind-v1");
    expected[16..32].copy_from_slice(&req[16..32]);
    expected[72..104].copy_from_slice(&req[72..104]);
    let planning = req[104..168] == [0; 64];
    for i in 0..2 {
        let k = 104 + i * 32;
        if s.mask & (1 << i) == 0 {
            expected[k..k + 32].copy_from_slice(&req[k..k + 32]);
        }
    }
    if !link.boundary()
        || req != expected
        || req[16..24] == [0; 8]
        || req[24..32] == [0; 8]
        || req[72..104] == [0; 32]
        || planning && s.mask != 0
        || !planning && (req[104..136] == [0; 32] || req[136..168] == [0; 32])
    {
        return reject(link, &s, req);
    }
    link.send(&s.reply(req))?;
    link.receive(&mut req)?;
    if s.root {
        let next = match s.boot {
            Boot::Blank => {
                name(&mut expected, b"select-v1");
                Boot::Selected
            }
            Boot::Selected => {
                name(&mut expected, b"accept-v1");
                Boot::Accepted
            }
            Boot::Accepted => return reject(link, &s, req),
        };
        if !L::WRITES || req != expected || !link.boundary() {
            return reject(link, &s, req);
        }
        if Snapshot::inspect(media, link, pages).as_ref() != Some(&s) {
            return unknown(link, req);
        }
        expected.fill(0);
        if !advance(link, next, &mut pages[0]) {
            return unknown(link, req);
        }
        let expected_after = Snapshot { boot: next, ..s };
        if Snapshot::inspect(media, link, pages).as_ref() != Some(&expected_after) {
            return unknown(link, req);
        }
        return link.send(&expected_after.reply(req));
    }
    name(
        &mut expected,
        if planning { b"plan-v1" } else { b"pair-v1" },
    );
    if req != expected {
        return reject(link, &s, req);
    }
    if planning {
        if !link.boundary() {
            return reject(link, &s, req);
        }
        if Snapshot::inspect(media, link, pages).as_ref() != Some(&s) {
            return unknown(link, req);
        }
        if !link.boundary() {
            return reject(link, &s, req);
        }
        let Some(pair) = link.fresh().and_then(|v| plan(s.board, v, pages)) else {
            return unknown(link, req);
        };
        hashes(&mut req, pair);
        link.send(&s.reply(req))?;
        link.send(&pages[0])?;
        return link.send(&pages[1]);
    }
    let Some(v) = prepared(link, &s, &req, pages) else {
        return reject(link, &s, req);
    };
    if Snapshot::inspect(media, link, pages).as_ref() != Some(&s) {
        return unknown(link, req);
    }
    if !link.boundary() {
        return reject(link, &s, req);
    }
    link.send(&s.reply(req))?;
    link.receive(&mut req)?;
    name(
        &mut expected,
        if s.mask == 0 {
            b"create-v1"
        } else {
            b"resume-v1"
        },
    );
    if !L::WRITES || !link.boundary() || req != expected {
        return reject(link, &s, req);
    }
    let Some(pair) = plan(s.board, v, pages) else {
        return reject(link, &s, req);
    };
    hashes(&mut expected, pair);
    if req != expected {
        return reject(link, &s, req);
    }
    if Snapshot::inspect(media, link, pages).as_ref() != Some(&s) {
        return unknown(link, req);
    }
    if !link.boundary() {
        return reject(link, &s, req);
    }
    // This stack-local exchange has no re-entry. No binding survives a write,
    // an error, cancellation or return to the command owner.
    expected.fill(0);
    #[cfg(any(af_f1_stage_writer, test))]
    let ok = stage_volume(media, pages, &s, v);
    #[cfg(not(any(af_f1_stage_writer, test)))]
    let ok = false;
    if !ok {
        return unknown(link, req);
    }
    let Some(after) = Snapshot::inspect(media, link, pages) else {
        return unknown(link, req);
    };
    if !after.root || after.volume != Some(v) || after.banks != pair {
        return unknown(link, req);
    }
    link.send(&after.reply(req))
}

#[cfg(any(af_f1_stage_writer, test))]
#[cfg_attr(af_f1_stage_writer, inline(never))]
fn stage_volume<F: Flash>(media: &mut Media<F>, pages: &mut Pair, s: &Snapshot, v: Volume) -> bool {
    let [p, q] = pages;
    let d = (&mut q[..DESCRIPTOR]).try_into().unwrap();
    if s.mask == 0 {
        v.prepare(media, d, p).is_ok()
    } else {
        s.volume == Some(v) && Volume::resume_install(media, s.board, d, p).ok() == Some(v)
    }
}

// Read both entire selector sectors and every journal sector before reporting S3/S4.
fn first_boot_state(device: &impl log::Pages, work: Image, scratch: &mut Page) -> Option<Boot> {
    let ota = atomfast_gateway::s1::expected(2)?;
    if work.slot != Slot::Zero || !device.read(ota.base, scratch) {
        return None;
    }
    let selected = scratch[..32] == otadata::initial(work);
    if (!selected && scratch[..32] != [255; 32])
        || scratch[32..].iter().any(|x| *x != 255)
        || !device.read(ota.base + PAGE as u32, scratch)
        || scratch.iter().any(|x| *x != 255)
    {
        return None;
    }
    let mut empty = true;
    for at in (log::BASE..log::END).step_by(PAGE) {
        if !device.read(at, scratch) {
            return None;
        }
        empty &= scratch.iter().all(|x| *x == 255);
    }
    if empty {
        return Some(if selected {
            Boot::Selected
        } else {
            Boot::Blank
        });
    }
    (selected
        && log::load(device)?
            == Journal {
                generation: 1,
                operation: 0,
                working: work,
                phase: Phase::Accepted,
            })
    .then_some(Boot::Accepted)
}

// S3 and S4 are separate commands. No retry, no erase, no caller-selected
// offset, body, image or journal generation.
fn advance<L: Link>(link: &mut L, next: Boot, scratch: &mut Page) -> bool {
    let work = link.work();
    if !L::WRITES || work.slot != Slot::Zero {
        return false;
    }
    let before = first_boot_state(link, work, scratch);
    if !link.boundary() {
        return false;
    }
    match (before, next) {
        (Some(Boot::Blank), Boot::Selected) => {
            let Some(ota) = atomfast_gateway::s1::expected(2) else {
                return false;
            };
            link.program(ota.base, &otadata::initial(work))
        }
        (Some(Boot::Selected), Boot::Accepted) => log::initialize(link, work),
        _ => false,
    }
}

// Reuse the journal encoder to constrain the two raw writes byte-for-byte.
// This small in-memory sink cannot touch flash. It is initialized for each
// check, and only represents generation 1.
struct InitialRecord([u8; 144]);
impl log::Pages for InitialRecord {
    fn read(&self, at: u32, dst: &mut [u8]) -> bool {
        if at < log::BASE || at >= log::END {
            return false;
        }
        let start = (at - log::BASE) as usize;
        dst.fill(255);
        if start < self.0.len() {
            let n = (self.0.len() - start).min(dst.len());
            dst[..n].copy_from_slice(&self.0[start..start + n]);
        }
        true
    }
    fn erase_sector(&mut self, at: u32) -> bool {
        at == log::BASE && self.0 == [255; 144]
    }
    fn program(&mut self, at: u32, data: &[u8]) -> bool {
        let Some(start) = at.checked_sub(log::BASE) else {
            return false;
        };
        let Some(dst) = self
            .0
            .get_mut(start as usize..)
            .and_then(|v| v.get_mut(..data.len()))
        else {
            return false;
        };
        dst.copy_from_slice(data);
        true
    }
}
fn short_write(at: u32, data: &[u8], work: Image) -> bool {
    if work.slot != Slot::Zero {
        return false;
    }
    if data.len() == 32 {
        return atomfast_gateway::s1::expected(2).is_some_and(|ota| at == ota.base)
            && data == otadata::initial(work);
    }
    let span = match (at.checked_sub(log::BASE), data.len()) {
        (Some(0), 128) => 0..128,
        (Some(128), 16) => 128..144,
        _ => return false,
    };
    let mut expected = InitialRecord([255; 144]);
    log::initialize(&mut expected, work) && data == &expected.0[span]
}
