//! AFQ1 §192. Fourth sector of each 32-page dictionary generation.
//! The emergency page of the same bank pins this page by CRC and generation.
use super::*;

#[cfg(feature = "f1-local")]
#[path = "loss_context/f1.rs"]
pub(super) mod f1;

const START: usize = 96;
const SIZE: usize = 72;
const END_ROWS: usize = START + 16 * SIZE;
// AFQ1 §263. Two 64-entry matrices, then working and frozen event
// counters. S1 uses slot 2 only.
pub(super) const DEPS: usize = END_ROWS + 8;
pub(super) const UNCONFIRMED: usize = END_ROWS + 2 * 512 + 8;
pub(super) const PIN_DEPS: usize = END_ROWS + 512;
pub(super) const PIN_COUNTS: usize = END_ROWS + 1536;
const TAG: &[u8; 4] = b"AFD1";
pub(super) fn dependencies(t: Totals, p: &Page) -> u64 {
    if t.events == 0 {
        0
    } else if &p[40..44] == TAG || &p[40..44] == MIXED {
        wide(p, DEPS)
    } else {
        u64::MAX
    }
}
// AFQ1 §§158,172. S1 reserves indices 1 and 2. The source number itself
// is a u32, never a shift count. Keep the immutable mapping and u64 totals
// in the unused tail after both dependency and counter matrices.
const ENV: usize = PIN_COUNTS + 512;
const END_ENV: usize = ENV + 62 * 12;
const _: () = assert!(ENV == 3296 && END_ENV <= PAGE);
const MIXED: &[u8; 4] = b"AFD2";
pub(super) fn entry(p: &Page, index: u32) -> Option<(u32, u64)> {
    if !(3..=64).contains(&index) {
        return None;
    }
    let k = ENV + (index as usize - 3) * 12;
    let source = u32::from_le_bytes(p[k..k + 4].try_into().ok()?);
    (source != 0).then(|| (source, wide(p, k + 4)))
}
pub(super) fn record(p: &mut Page, stream: u32) -> Option<u32> {
    if stream <= 1 || stream == super::super::events::STREAM {
        return None;
    }
    for i in 3..=64 {
        let (id, n) = entry(p, i).unwrap_or((stream, 0));
        if id == stream {
            let k = ENV + (i as usize - 3) * 12;
            p[k..k + 4].copy_from_slice(&stream.to_le_bytes());
            put(p, k + 4, n.checked_add(1)?);
            p[40..44].copy_from_slice(MIXED);
            return Some(i);
        }
    }
    None
}
fn valid_environment(t: Totals, p: &Page) -> bool {
    #[cfg(feature = "f1-local")]
    if !f1::valid(p, t) {
        return false;
    }
    #[cfg(not(feature = "f1-local"))]
    if p[END_ENV..].iter().any(|&v| v != 0) {
        return false;
    }
    if t.environment == 0 {
        return &p[40..44] == TAG && p[ENV..END_ENV].iter().all(|&v| v == 0);
    }
    if &p[40..44] != MIXED {
        return false;
    }
    let mut sum = 0u64;
    for i in 3..=64 {
        let Some((id, n)) = entry(p, i) else {
            return sum == t.environment
                && p[ENV + (i as usize - 3) * 12..END_ENV]
                    .iter()
                    .all(|&v| v == 0);
        };
        if id <= 1
            || id == super::super::events::STREAM
            || n == 0
            || (!cfg!(feature = "f1-local") && n > CAPACITY as u64)
            || (3..i).any(|j| entry(p, j).is_some_and(|x| x.0 == id))
        {
            return false;
        }
        let Some(next) = sum.checked_add(n) else {
            return false;
        };
        sum = next;
    }
    sum == t.environment
}
fn valid_accounting(t: Totals, p: &Page) -> bool {
    if p[40..44] == [0; 4] {
        return !cfg!(feature = "f1-local")
            && t.environment == 0
            && p[END_ROWS..].iter().all(|&x| x == 0);
    }
    valid_environment(t, p)
        && (matches!(wide(p, DEPS), 0 | 1 | u64::MAX)
            || (cfg!(feature = "f1-local")
                && wide(p, DEPS) & 2 == 0
                && (3..=64)
                    .all(|i| wide(p, DEPS) & (1u64 << (i - 1)) == 0 || entry(p, i).is_some())))
        && (t.events != 0 || wide(p, DEPS) == 0)
        && (wide(p, UNCONFIRMED) == t.events
            || (cfg!(feature = "f1-local") && wide(p, UNCONFIRMED) < t.events))
        && p[END_ROWS..DEPS]
            .iter()
            .chain(&p[DEPS + 8..PIN_DEPS])
            .chain(&p[PIN_DEPS + 512..UNCONFIRMED])
            .chain(&p[UNCONFIRMED + 8..PIN_COUNTS])
            .all(|&x| x == 0)
}
fn sector(bank: u8) -> u32 {
    71 + 32 * u32::from(bank)
}

fn identity(target: &[u8], generation: u64, revision: u64, medium: &[u8]) -> Option<[u8; 64]> {
    let mut bytes = [0; 64];
    if target == [0; 24] {
        return (generation == 0).then_some(bytes);
    }
    if generation == 0 || revision == 0 {
        return None;
    }
    bytes[..24].copy_from_slice(target);
    // M1ST 40..64 is the S1 medium binding (revision plus medium).
    put(&mut bytes, 24, revision);
    bytes[32..48].copy_from_slice(medium);
    put(&mut bytes, 48, generation);
    put(&mut bytes, 56, revision);
    Some(bytes)
}
pub(super) fn current(d: &Descriptor) -> Option<[u8; 64]> {
    identity(&d[8..32], wide(d, 32), wide(d, 40), &d[48..64])
}
pub(super) fn find(p: &Page, key: &[u8; 64]) -> Option<u8> {
    (0..16)
        .find(|&i| {
            wide(p, 64) & (1 << i) != 0 && p[START + i * SIZE..START + i * SIZE + 64] == key[..]
        })
        .map(|i| i as u8)
}
fn valid(p: &Page) -> bool {
    let mask = wide(p, 64);
    if mask == 0 || mask > 65535 || wide(p, 88) >= 16 {
        return false;
    }
    for i in 0..16 {
        let k = START + i * SIZE;
        if mask & (1 << i) == 0 {
            if p[k..k + SIZE] != [0; SIZE] {
                return false;
            }
        } else {
            let Some(key) = identity(
                &p[k..k + 24],
                wide(p, k + 48),
                wide(p, k + 56),
                &p[k + 32..k + 48],
            ) else {
                return false;
            };
            if wide(p, k + 64) != i as u64 || p[k..k + 64] != key || find(p, &key) != Some(i as u8)
            {
                return false;
            }
        }
    }
    true
}
impl<F: Flash> Store<'_, F> {
    // Input p is the validated M1LQ page. Reuse it for the dictionary.
    pub(super) fn contexts(&mut self, t: Totals, p: &mut Page) -> Result<u64, Error<F::Error>> {
        if t.count() == 0 {
            if t != Totals::default() {
                return Err(Error::Dependencies);
            }
            p.fill(0);
            return Ok(0);
        }
        let frozen = debt::frozen(p);
        let mut hash = sha2::Sha256::new();
        use sha2::Digest;
        let expected: [u8; 32] = p[184..216].try_into().unwrap();
        if frozen {
            hash.update(&p[debt::START..]);
        }
        let bank = p[5];
        let g = wide(p, 32);
        let crc: [u8; 4] = p[40..44].try_into().unwrap();
        self.media
            .read(Region::Protected, sector(bank) * PAGE as u32, p)?;
        if !sealed(p, b"M1LC", self.instance(), g, &crc)
            || wide(p, 32) != g
            || p[5..8] != [bank, 0, 0]
            || p[44..60] != [0; 16]
            || !valid_accounting(t, p)
            || wide(p, 72) != t.last_id
            || wide(p, 80) != g
            || !valid(p)
        {
            return Err(Error::Dependencies);
        }
        if frozen {
            hash.update(&p[PIN_COUNTS..PIN_COUNTS + 512]);
            hash.update(&p[PIN_DEPS..PIN_DEPS + 512]);
            if hash.finalize()[..] != expected {
                return Err(Error::Dependencies);
            }
        } else if p[PIN_COUNTS..PIN_COUNTS + 512]
            .iter()
            .chain(&p[PIN_DEPS..PIN_DEPS + 512])
            .any(|&x| x != 0)
        {
            return Err(Error::Dependencies);
        }
        Ok(wide(p, 64))
    }
    pub(super) fn prepare_context(
        &mut self,
        d: &Descriptor,
        prev: Totals,
        next: Totals,
        added: u64,
        g: u64,
        p: &mut Page,
        pin: debt::Pin<'_>,
        environment: Option<u32>,
        confirmed: bool,
    ) -> Result<(u8, [u8; 4], u32), Error<F::Error>> {
        let mask = self.contexts(prev, p)?;
        for (at, src) in [(PIN_DEPS, 2432), (PIN_COUNTS, 1920)] {
            match pin {
                debt::Pin::Clear => p[at..at + 512].fill(0),
                debt::Pin::Keep => {}
                debt::Pin::Save(b, _) => p[at..at + 512].copy_from_slice(&b[src..src + 512]),
            }
        }
        let key = current(d).ok_or(Error::Dependencies)?;
        let index = if let Some(i) = find(p, &key) {
            i
        } else {
            let i = (0..16)
                .map(|j| (wide(p, 88) as usize + j) % 16)
                .find(|&i| mask & (1 << i) == 0)
                .ok_or(Error::Exhausted)?;
            let k = START + SIZE * i;
            p[k..k + 64].copy_from_slice(&key);
            put(p, k + 64, i as u64);
            put(p, 64, mask | (1 << i));
            put(p, 88, ((i + 1) % 16) as u64);
            i as u8
        };
        let required = dependencies(prev, p) | added;
        let stream = if let Some(source) = environment {
            record(p, source).ok_or(Error::Exhausted)?
        } else {
            if next.environment == 0 {
                p[40..44].copy_from_slice(TAG);
            }
            1
        };
        put(p, DEPS, required);
        let unconfirmed = if cfg!(feature = "f1-local") {
            let add = u64::from(!confirmed && next.events != prev.events);
            wide(p, UNCONFIRMED)
                .checked_add(add)
                .ok_or(Error::Exhausted)?
        } else {
            next.events
        };
        put(p, UNCONFIRMED, unconfirmed);
        put(p, 72, next.last_id);
        #[cfg(feature = "f1-local")]
        f1::stamp(p, prev, next).ok_or(Error::Dependencies)?;
        // The root reserves all numbers through g, including skipped ones.
        put(p, 80, g);
        p[5] = d[BASE + 5] ^ 1;
        let crc = seal(p, b"M1LC", self.instance(), g);
        self.stage(Region::Protected, sector(p[5]), p)?;
        Ok((index, crc, stream))
    }
    pub(crate) fn allow_loss_binding(
        &mut self,
        b: super::super::status::Binding,
        d: &Descriptor,
        p: &mut Page,
    ) -> Result<(), Error<F::Error>> {
        let t = self.summary(d, p, self.generation())?;
        let mask = self.contexts(t, p)?;
        let key = identity(&b.target, b.database_generation, b.revision, &b.medium)
            .ok_or(Error::Dependencies)?;
        if mask == 65535 && find(p, &key).is_none() {
            return Err(Error::Exhausted);
        }
        Ok(())
    }
}

#[cfg(all(test, not(feature = "f1-local")))]
mod tests {
    use super::*;
    #[test]
    fn legacy_counts_cannot_prove_absence_of_links() {
        let mut p = [0; PAGE];
        let t = Totals {
            events: 7,
            ..Totals::default()
        };
        assert!(valid_accounting(t, &p));
        assert_eq!(dependencies(t, &p), u64::MAX);
        p[40..44].copy_from_slice(TAG);
        assert!(!valid_accounting(t, &p));
        put(&mut p, UNCONFIRMED, 7);
        assert!(valid_accounting(t, &p));
        put(&mut p, DEPS, 4);
        assert!(!valid_accounting(t, &p));
        put(&mut p, DEPS, 1);
        assert!(valid_accounting(t, &p));
        p[DEPS + 8] = 1;
        assert!(!valid_accounting(t, &p));
    }
}
#[cfg(all(test, feature = "f1-local"))]
#[test]
fn f1_reject_legacy_and_corrupt_dictionary_tails() {
    let mut p = [0; PAGE];
    p[40..44].copy_from_slice(b"AFD1");
    let t = Totals {
        lost: 2,
        last_id: 12,
        ..Totals::default()
    };
    put(&mut p, 72, 12);
    let good = |p: &Page| valid_accounting(t, p);
    assert!(!good(&p));
    p[4040..4048].copy_from_slice(b"F1ER\x01\0\0\0");
    put(&mut p, 4048, 2);
    assert!(good(&p));
    for i in [3296, 4039, 4040, 4044, 4048, 4056, 4095] {
        p[i] ^= 1;
        assert!(!good(&p));
        p[i] ^= 1;
    }
}
