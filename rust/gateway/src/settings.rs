//! S1 project settings. Seven 4032-byte payloads per generation. A bank
//! becomes live only when its own selector has been durably published.
//! Serialization of non-BLE fields is owned by their respective modules.
use crate::{
    config::Selection,
    gatt::Peer,
    media::{self, Bank, Flash, Media, Region, PAGE},
    selection_record,
};
use atomfast_core::afm::{page_crc, Page};

const BODY: usize = PAGE - 64;
const COUNT: usize = 7;
pub const CAPACITY: usize = COUNT * BODY;
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Media(media::Error<E>),
    Size,
    Invalid,
    Conflict,
    Exhausted,
    CatalogFull,
    Uncertain,
}
impl<E> From<media::Error<E>> for Error<E> {
    fn from(e: media::Error<E>) -> Self {
        Self::Media(e)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Active {
    pub generation: u64,
    pub selection: Selection,
    pub peer: Option<Peer>,
    pub len: usize,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Head {
    generation: u64,
    len: usize,
    crc: [u32; COUNT],
}
fn index(g: u64) -> usize {
    ((g - 1) & 1) as usize
}
fn bank(i: usize) -> Bank {
    if i == 0 {
        Bank::A
    } else {
        Bank::B
    }
}
fn seal(p: &mut Page) -> u32 {
    let crc = page_crc(p);
    p[60..64].copy_from_slice(&crc.to_le_bytes());
    crc
}
fn word(p: &Page, i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}
impl Head {
    fn pages(self) -> usize {
        self.len.div_ceil(BODY)
    }
    fn header(self, p: &mut Page, page: Option<usize>) {
        p.fill(0);
        p[..4].copy_from_slice(if page.is_some() { b"M1CF" } else { b"M1CS" });
        p[4] = 1;
        p[5] = index(self.generation) as u8;
        p[6] = page.map_or(255, |v| v as u8);
        p[7] = self.pages() as u8;
        p[8..16].copy_from_slice(&self.generation.to_le_bytes());
        p[16..20].copy_from_slice(&(self.len as u32).to_le_bytes());
        if page.is_none() {
            for (out, c) in p[20..48].chunks_exact_mut(4).zip(self.crc) {
                out.copy_from_slice(&c.to_le_bytes());
            }
        }
    }
    fn selector(p: &Page, i: usize) -> Option<Self> {
        let g = u64::from_le_bytes(p[8..16].try_into().ok()?);
        let len = word(p, 16) as usize;
        if g == 0 || index(g) != i || !(selection_record::SIZE..=CAPACITY).contains(&len) {
            return None;
        }
        let n = len.div_ceil(BODY);
        if &p[..4] != b"M1CS"
            || p[4..8] != [1, i as u8, 255, n as u8]
            || p[20 + 4 * n..60].iter().any(|v| *v != 0)
            || p[64..].iter().any(|v| *v != 0)
            || word(p, 60) != page_crc(p)
        {
            return None;
        }
        Some(Self {
            generation: g,
            len,
            crc: core::array::from_fn(|j| word(p, 20 + j * 4)),
        })
    }
    fn read<F: Flash>(
        self,
        m: &mut Media<F>,
        page: usize,
        p: &mut Page,
    ) -> Result<usize, Error<F::Error>> {
        let i = index(self.generation);
        m.read(Region::Config(bank(i)), (page * PAGE) as u32, p)?;
        let n = (self.len - page * BODY).min(BODY);
        if &p[..4] != b"M1CF"
            || p[4..8] != [1, i as u8, page as u8, self.pages() as u8]
            || p[8..16] != self.generation.to_le_bytes()
            || word(p, 16) as usize != self.len
            || p[20..60] != [0; 40]
            || word(p, 60) != self.crc[page]
            || page_crc(p) != self.crc[page]
            || p[64 + n..].iter().any(|v| *v != 0)
        {
            return Err(Error::Invalid);
        }
        Ok(n)
    }
}
fn selected<F: Flash>(m: &mut Media<F>, p: &mut Page) -> Result<Option<Head>, Error<F::Error>> {
    let mut heads = [None; 2];
    for (i, h) in heads.iter_mut().enumerate() {
        m.read(Region::Selector, (i * PAGE) as u32, p)?;
        if p.iter().all(|v| *v == 255) {
            continue;
        }
        *h = Some(Head::selector(p, i).ok_or(Error::Uncertain)?);
    }
    match heads {
        [Some(a), Some(b)] if a.generation.abs_diff(b.generation) != 1 => Err(Error::Uncertain),
        [Some(a), Some(b)] => Ok(Some(if a.generation > b.generation { a } else { b })),
        [Some(h), None] | [None, Some(h)] => {
            // Only the first provisioning can have a single selector and
            // a pristine other bank. Otherwise a fully erased new selector
            // could resurrect a previously removed peer.
            if h.generation != 1 {
                return Err(Error::Uncertain);
            }
            for page in 0..COUNT {
                m.read(Region::Config(Bank::B), (page * PAGE) as u32, p)?;
                if p.iter().any(|v| *v != 255) {
                    return Err(Error::Uncertain);
                }
            }
            Ok(Some(h))
        }
        [None, None] => {
            for b in [Bank::A, Bank::B] {
                for i in 0..COUNT {
                    m.read(Region::Config(b), (i * PAGE) as u32, p)?;
                    if p.iter().any(|v| *v != 255) {
                        return Err(Error::Uncertain);
                    }
                }
            }
            Ok(None)
        }
    }
}
/// Section 16 needs both retained generations. The normal loader can ignore
/// corruption in an inactive bank. Inventory cannot treat it as readable.
#[cfg(not(feature = "f1-local"))]
pub(crate) fn inspect<F: Flash>(
    m: &mut Media<F>,
    p: &mut Page,
    buf: &mut [u8],
    valid: impl Fn(&[u8]) -> bool,
) -> Option<bool> {
    let Some(active) = selected(m, p).ok()? else {
        return Some(false); // selected checked both selectors and all 14 pages
    };
    for generation in [active.generation, active.generation - 1] {
        if generation == 0 {
            continue; // selected already checked the pristine other bank
        }
        let i = index(generation);
        m.read(Region::Selector, (i * PAGE) as u32, p).ok()?;
        let h = Head::selector(p, i)?;
        if h.generation != generation || h.len > buf.len() {
            return None;
        }
        for j in 0..COUNT {
            if j < h.pages() {
                let n = h.read(m, j, p).ok()?;
                buf[j * BODY..j * BODY + n].copy_from_slice(&p[64..64 + n]);
            } else {
                m.read(Region::Config(bank(i)), (j * PAGE) as u32, p).ok()?;
                if p.iter().any(|&v| v != 255) {
                    return None;
                }
            }
        }
        if !valid(&buf[..h.len]) {
            return None;
        }
    }
    Some(true)
}
#[cfg(feature = "f1-local")]
fn local_settings(bytes: &[u8]) -> bool {
    bytes.len() <= crate::wifi_record::END && crate::wifi_record::decode(bytes).is_some()
}

#[cfg(all(test, feature = "f1-local"))]
#[test]
fn f1_rejects_nonlocal_settings_before_commit_or_load() {
    let mut buf = [0; crate::wifi_record::END + 216];
    let wifi = crate::wifi_record::initial();
    buf[..wifi.len()].copy_from_slice(&wifi);
    assert!(local_settings(&buf[..selection_record::SIZE]));
    assert!(local_settings(&wifi));
    assert!(!local_settings(&buf[..wifi.len() - 1]));
    assert!(!local_settings(&buf[..wifi.len() + 1]));
    assert!(!local_settings(&buf));
}

/// Never fall back to a previously bound peer on corrupt live data.
/// The destination is valid only on success. A completely erased pair
/// is distinct from a failed initial provision.
pub fn load<F: Flash>(
    m: &mut Media<F>,
    p: &mut Page,
    mut out: Option<&mut [u8]>,
) -> Result<Option<Active>, Error<F::Error>> {
    let Some(h) = selected(m, p)? else {
        return Ok(None);
    };
    #[cfg(feature = "f1-local")]
    if h.len > crate::wifi_record::END {
        return Err(Error::Invalid);
    }
    if out.as_ref().is_some_and(|v| v.len() < h.len) {
        return Err(Error::Size);
    }
    let mut binding = None;
    for page in 0..h.pages() {
        let n = h.read(m, page, p)?;
        if page == 0 {
            #[cfg(feature = "f1-local")]
            if !local_settings(&p[64..64 + n]) {
                return Err(Error::Invalid);
            }
            binding = selection_record::decode(&p[64..64 + n]);
        }
        if let Some(dst) = out.as_deref_mut() {
            dst[page * BODY..page * BODY + n].copy_from_slice(&p[64..64 + n]);
        }
    }
    let (selection, peer) = binding.ok_or(Error::Invalid)?;
    Ok(Some(Active {
        generation: h.generation,
        selection,
        peer,
        len: h.len,
    }))
}
/// expected=0 is reserved for explicit provisioning. A configuration-only
/// change may retain the exact binding. A selection edit advances by one.
pub fn commit<F: Flash>(
    m: &mut Media<F>,
    expected: u64,
    bytes: &[u8],
    p: &mut Page,
) -> Result<Active, Error<F::Error>> {
    if !(selection_record::SIZE..=CAPACITY).contains(&bytes.len()) {
        return Err(Error::Size);
    }
    #[cfg(feature = "f1-local")]
    if !local_settings(bytes) {
        return Err(Error::Invalid);
    }
    let (selection, peer) = selection_record::decode(bytes).ok_or(Error::Invalid)?;
    let generation = expected.checked_add(1).ok_or(Error::Exhausted)?;
    match load(m, p, None)? {
        None if expected == 0 => {}
        Some(old) if old.generation == expected => {
            if !(old.selection == selection && old.peer == peer)
                && old.selection.revision.checked_add(1) != Some(selection.revision)
            {
                return Err(Error::Conflict);
            }
        }
        _ => return Err(Error::Conflict),
    }
    let mut h = Head {
        generation,
        len: bytes.len(),
        crc: [0; COUNT],
    };
    let i = index(generation);
    for (j, chunk) in bytes.chunks(BODY).enumerate() {
        h.header(p, Some(j));
        p[64..64 + chunk.len()].copy_from_slice(chunk);
        h.crc[j] = seal(p);
        m.stage(Region::Config(bank(i)), j as u32, p)?;
    }
    for (j, chunk) in bytes.chunks(BODY).enumerate() {
        h.read(m, j, p)?;
        if &p[64..64 + chunk.len()] != chunk {
            return Err(Error::Invalid);
        }
    }
    h.header(p, None);
    seal(p);
    m.stage(Region::Selector, i as u32, p)?;
    let active = load(m, p, None)?.ok_or(Error::Uncertain)?;
    if active.generation != generation
        || active.selection != selection
        || active.peer != peer
        || active.len != bytes.len()
    {
        return Err(Error::Uncertain);
    }
    Ok(active)
}

/// Update only the verified selection prefix. Never overwrite concurrent
/// network/settings changes. A write error may have occurred after the
/// selector reached flash. Re-read both banks before reporting the result.
pub fn select<F: Flash, D: crate::radio_task::Driver>(
    m: &mut Media<F>,
    radio: &mut crate::radio_task::Task<D>,
    expected: u64,
    peer: Option<Peer>,
    scratch: &mut [u8],
    p: &mut Page,
) -> Result<Active, Error<F::Error>> {
    let before = load(m, p, Some(scratch))?.ok_or(Error::Invalid)?;
    if before.generation != expected
        || before.selection != radio.selection()
        || before.peer != radio.committed_peer()
    {
        return Err(Error::Conflict);
    }
    let w = radio
        .begin(before.selection.revision, peer)
        .map_err(|_| Error::Conflict)?;
    let bytes = &mut scratch[..before.len];
    if !selection_record::encode(bytes, w.candidate(), peer) {
        let _ = radio.finish(w, false);
        return Err(Error::Invalid);
    }
    let result = commit(m, expected, bytes, p);
    let committed = match result {
        Ok(v) => v,
        Err(e) => match load(m, p, None) {
            Ok(Some(v)) if v == before => {
                let _ = radio.finish(w, false);
                return Err(e);
            }
            Ok(Some(v))
                if expected.checked_add(1) == Some(v.generation)
                    && v.selection == w.candidate()
                    && v.peer == peer
                    && v.len == before.len =>
            {
                v
            }
            _ => {
                radio.stop_for_recovery();
                return Err(Error::Uncertain);
            }
        },
    };
    if radio.finish(w, true).is_err() {
        radio.stop_for_recovery();
        return Err(Error::Uncertain);
    }
    Ok(committed)
}
