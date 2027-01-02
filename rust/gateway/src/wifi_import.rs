//! Only Waterfall's single-page, two-string ESP-IDF NVS v2 image is admitted.
//! All subsequent pages, unused slots, padding and reserved bits must be erased.
#![forbid(unsafe_code)]
use crate::{network::Station, stream_hash::StreamHash};
use atomfast_core::afm::Page;

pub(crate) struct Pair {
    name: [u8; 32],
    password: [u8; 64],
    lengths: [u8; 2],
}

impl Pair {
    pub(crate) fn new(name: &[u8], password: &[u8]) -> Option<Self> {
        // SSID is byte-exact, including leading and trailing spaces.
        core::str::from_utf8(name).ok()?;
        let station = Station::new(name, password)?;
        Some(Self::from_station(&station))
    }
    pub(crate) fn from_station(station: &Station<'_>) -> Self {
        let mut name = [0; 32];
        let mut password = [0; 64];
        let n = station.copy_to(&mut name, &mut password);
        Self { name, password, lengths: [n, station.passphrase_len() as u8] }
    }
    pub(crate) fn station(&self) -> Option<Station<'_>> {
        Station::new(&self.name[..self.lengths[0] as usize],
            &self.password[..self.lengths[1] as usize])
    }
    pub(crate) fn marker(&self, instance: [u8; 24]) -> Option<[u8; 32]> {
        let mut h = StreamHash::new()?;
        h.push(b"F1 wifi import v1")?;
        h.push(&instance)?;
        h.push(&self.lengths)?;
        h.push(&self.name)?;
        h.push(&self.password)?;
        h.finish()
    }
}

fn ff(bytes: &[u8]) -> bool { bytes.iter().all(|&b| b == 255) }

// zlib.crc32(data, 0xffffffff), as used by esp_idf_nvs_partition_gen.
fn crc(parts: &[&[u8]]) -> [u8; 4] {
    let mut sum = 0u32;
    for &part in parts {
        for &b in part {
            sum ^= u32::from(b);
            for _ in 0..8 {
                sum = (sum >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(sum & 1));
            }
        }
    }
    (!sum).to_le_bytes()
}

fn entry(b: &[u8], prefix: [u8; 4], key: &[u8; 4]) -> bool {
    b[..4] == prefix && b[4..8] == crc(&[&b[..4], &b[8..32]])
        && b[8..12] == key[..] && b[12..24] == [0; 12]
}

fn string<'a>(b: &'a [u8], key: &[u8; 4], max: usize) -> Option<(&'a [u8], usize)> {
    let n = u16::from_le_bytes([b[24], b[25]]) as usize;
    if !(1..=max+1).contains(&n) { return None; }
    let span = 1 + n.div_ceil(32);
    let data = &b[32..32+n];
    if !entry(b, [1, 0x21, span as u8, 255], key) || !ff(&b[26..28])
        || b[28..32] != crc(&[data]) || data[n-1] != 0
        || !ff(&b[32+n..32*span]) { return None; }
    Some((&data[..n-1], span))
}

fn parse(p: &Page) -> Option<Pair> {
    if p[..9] != [254,255,255,255,0,0,0,0,254] || !ff(&p[9..28])
        || p[28..32] != crc(&[&p[4..28]]) || !entry(&p[64..96], [0,1,1,255], b"wifi")
        || p[88] != 1 || !ff(&p[89..96]) { return None; }
    let (name, a) = string(&p[96..], b"ssid", 32)?;
    let (password, b) = string(&p[96+32*a..], b"pass", 64)?;
    let used = 1+a+b;
    let mut bitmap = [255; 32];
    for i in 0..used { bitmap[i/4] &= !(1 << (2*(i%4))); }
    if p[32..64] != bitmap || !ff(&p[64+used*32..]) { return None; }
    Pair::new(name, password)
}

/// None rejects the entire image. Some(None) means all six sectors are erased.
pub(crate) fn inspect(p: &mut Page, mut read: impl FnMut(u32, &mut Page) -> bool)
    -> Option<Option<Pair>> {
    if !read(0,p) { return None; }
    let pair = if ff(p) { None } else { Some(parse(p)?) };
    for at in (0x1000..0x6000).step_by(4096) {
        if !read(at,p) || !ff(p) { return None; }
    }
    Some(pair)
}

/// Only a new configuration or a matching first Pending record can participate.
/// A missing marker is terminal even if credentials later reappear in NVS.
pub(crate) trait Storage {
    fn intent(&mut self) -> Option<Option<[u8; 32]>>;
    fn initial_or_pending(&mut self) -> Option<Option<Pair>>;
    fn source(&mut self) -> Option<Pair>;
    fn connect(&mut self, pair: &Pair) -> Option<()>;
    fn clear_source(&mut self, pending: &Pair) -> Option<()>;
    fn complete(&mut self) -> Option<()>;
}

pub(crate) fn transfer(storage: &mut impl Storage, instance: [u8; 24]) -> Option<()> {
    let Some(expected) = storage.intent()? else { return Some(()); };
    let pending = match storage.initial_or_pending()? {
        Some(p) => p,
        None => {
            let source = storage.source()?;
            if source.marker(instance)? != expected { return None; }
            storage.connect(&source)?;
            storage.initial_or_pending()??
        }
    };
    if pending.marker(instance)? != expected { return None; }
    storage.clear_source(&pending)?;
    storage.complete()?;
    storage.intent()?.is_none().then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: [u8; 24] = [7; 24];
    fn sample() -> Pair { Pair::new(b"demo", b"").unwrap() }
    struct Model {
        step: u8, intent: bool, source: bool, pending: bool, writes: usize,
    }
    impl Storage for Model {
        fn intent(&mut self) -> Option<Option<[u8;32]>> {
            Some(if self.intent { Some(sample().marker(ID)?) } else { None })
        }
        fn initial_or_pending(&mut self) -> Option<Option<Pair>> {
            if self.step == 5 { return None; } // existing Verified, Reset or other generation
            if self.step == 6 { return Some(Pair::new(b"other", b"")); }
            Some(self.pending.then(sample))
        }
        fn source(&mut self) -> Option<Pair> { self.source.then(sample) }
        fn connect(&mut self, _: &Pair) -> Option<()> {
            if self.step == 1 { return None; }
            self.pending = true;
            self.writes += 1;
            (self.step != 2).then_some(())
        }
        fn clear_source(&mut self, _: &Pair) -> Option<()> {
            assert!(self.pending);
            if self.step == 3 { return None; }
            self.source = false;
            Some(())
        }
        fn complete(&mut self) -> Option<()> {
            assert!(!self.source && self.pending);
            if self.step == 4 { return None; }
            self.intent = false;
            Some(())
        }
    }
    #[test]
    fn repeat_after_interrupted_write_readback_or_cleanup() {
        for step in 1..=4 {
            let mut m = Model { step, intent:true, source:true, pending:false, writes:0 };
            assert!(transfer(&mut m, ID).is_none());
            assert!(m.intent && (m.source || m.pending));
            m.step = 0;
            assert!(transfer(&mut m, ID).is_some());
            assert!(m.pending && !m.source && !m.intent && m.writes == 1);
            m.source = true;
            m.pending = false;
            assert!(transfer(&mut m, ID).is_some());
            assert!(m.source && !m.pending && m.writes == 1);
        }
    }
    #[test]
    fn no_import_for_other_volume_or_existing_configuration() {
        for step in [0, 5, 6] {
            let mut m = Model { step, intent:true, source:true, pending:false, writes:0 };
            assert!(transfer(&mut m, if step == 0 { [8;24] } else { ID }).is_none());
            assert!(m.source && m.intent && m.writes == 0);
        }
    }
    #[test]
    fn require_every_sector_even_when_first_is_erased() {
        for at in (0..0x6000).step_by(4096) {
            assert!(inspect(&mut [0;4096], |offset,p| {p.fill(255); offset!=at}).is_none());
            assert!(inspect(&mut [0;4096], |offset,p| {
                p.fill(255); if offset==at {p[4095]=0;} true
            }).is_none());
        }
    }
}
