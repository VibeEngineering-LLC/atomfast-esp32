use super::*;
use atomfast_gateway::{afm_store::status::Binding, media::Partition};
use std::collections::BTreeMap;

const BOARD: [u8; 6] = [2; 6];
const V: Volume = Volume {
    board: BOARD,
    instance: [4; 24],
    accounting_area: Some([5; 24]),
    binding: Binding {
        medium: [6; 16],
        revision: 1,
        target: [0; 24],
        database_generation: 0,
    },
};
const BASE: u32 = 3008 + 4665;
#[derive(Default)]
struct Disk {
    pages: BTreeMap<u32, Page>,
    writes: Vec<u32>,
    stop: Option<usize>,
}
impl Flash for &mut Disk {
    type Error = ();
    fn check_s1(&mut self, _: u32, _: Partition) -> Result<(), ()> {
        Ok(())
    }
    fn read(&mut self, p: Partition, off: u32, d: &mut [u8]) -> Result<(), ()> {
        let at = (p.base + off) as usize;
        match self.pages.get(&((at / PAGE) as u32)) {
            Some(data) => d.copy_from_slice(&data[at % PAGE..at % PAGE + d.len()]),
            None => d.fill(255),
        }
        Ok(())
    }
    fn erase_sector(&mut self, p: Partition, off: u32) -> Result<(), ()> {
        if self.stop == Some(self.writes.len()) {
            return Err(());
        }
        let page = (p.base + off) / PAGE as u32;
        assert!(!self.pages.contains_key(&page));
        self.writes.push(page - BASE);
        Ok(())
    }
    fn program(&mut self, p: Partition, off: u32, d: &[u8]) -> Result<(), ()> {
        self.pages
            .insert((p.base + off) / PAGE as u32, d.try_into().unwrap());
        Ok(())
    }
}

#[test]
fn plan_and_canonical_pair() {
    let mut pages = [[0; PAGE]; 2];
    let hashes = plan(BOARD, V, &mut pages).unwrap();
    assert_eq!(pages[0][..8], *b"M1ID\x03\x00\xd8\x00");
    assert_ne!(hashes[0], hashes[1]);
    let mut scratch = [0; PAGE];
    for i in 0..2 {
        assert!(canonical(BOARD, i, &pages[i], &mut scratch) == Some(V));
        assert!(canonical([3; 6], i, &pages[i], &mut scratch).is_none());
        assert!(canonical(BOARD, 1 - i, &pages[i], &mut scratch).is_none());
        pages[i][4095] ^= 1;
        assert!(canonical(BOARD, i, &pages[i], &mut scratch).is_none());
    }
    {
        let mut bad = V;
        bad.accounting_area = None;
        assert!(plan(BOARD, bad, &mut pages).is_none());
        bad = V;
        bad.binding.revision = 2;
        assert!(plan(BOARD, bad, &mut pages).is_none());
        bad.binding.target = [7; 24];
        bad.binding.database_generation = 1;
        bad.binding.revision = 1;
        assert!(plan(BOARD, bad, &mut pages).is_none());
    }
}
#[derive(Default)]
struct Host {
    sent: Vec<Vec<u8>>,
    pending: Vec<u8>,
    saved: Vec<u8>,
    edits: Vec<(usize, usize, u8)>,
    input: usize,
    nonce: u8,
    blocked: bool,
    late: Option<usize>,
    partial: Option<usize>,
    command: Option<&'static [u8]>,
    boot: Option<Vec<u8>>,
    cut_seal: bool,
}
const W: Image = Image {
    slot: Slot::Zero,
    sha256: [8; 32],
};
impl log::Pages for Host {
    fn read(&self, at: u32, buf: &mut [u8]) -> bool {
        let offset = match at {
            0x10000..0x12000 => at as usize - 0x10000,
            log::BASE..log::END => at as usize - log::BASE as usize + 2 * PAGE,
            _ => return false,
        };
        if let Some(bytes) = &self.boot {
            buf.copy_from_slice(&bytes[offset..offset + buf.len()])
        } else {
            buf.fill(255)
        }
        true
    }
    fn erase_sector(&mut self, at: u32) -> bool {
        assert_eq!(at, log::BASE);
        assert!(self.boot.as_ref().unwrap()[2 * PAGE..]
            .iter()
            .all(|x| *x == 255));
        true
    }
    fn program(&mut self, at: u32, buf: &[u8]) -> bool {
        assert!(short_write(at, buf, W));
        if at == 0x10000 {
            assert_eq!(buf, otadata::initial(W));
            let b = self.boot.get_or_insert_with(|| vec![255; 5 * PAGE]);
            b[..32].copy_from_slice(buf);
            return true;
        }
        if self.cut_seal && at == log::BASE + 128 {
            return false;
        }
        let offset = at as usize - log::BASE as usize + 2 * PAGE;
        self.boot.as_mut().unwrap()[offset..offset + buf.len()].copy_from_slice(buf);
        true
    }
}
impl Link for Host {
    const WRITES: bool = true;
    fn work(&self) -> Image {
        W
    }
    fn guard(&mut self, _: &mut Page) -> Option<[u8; 6]> {
        if self.late == Some(self.input) {
            self.pending.push(0xff);
        }
        (!self.blocked).then_some(BOARD)
    }
    fn nonce(&mut self) -> Option<Hash> {
        self.nonce += 1;
        Some([self.nonce; 32])
    }
    fn fresh(&mut self) -> Option<Volume> {
        Some(V)
    }
    fn send(&mut self, data: &[u8]) -> Option<()> {
        self.sent.push(data.to_vec());
        Some(())
    }
    fn receive(&mut self, out: &mut [u8]) -> Option<()> {
        if self.pending.is_empty() {
            let mut req = self.sent.last()?[..200].to_vec();
            req.resize(256, 0);
            req[..16].fill(0);
            let cmd: &[u8] = match self.input {
                0 => {
                    req[16] = 1;
                    req[24] = self.nonce;
                    req[72] = 1;
                    if !self.saved.is_empty() {
                        for i in 0..2 {
                            req[104 + i * 32..136 + i * 32].copy_from_slice(&Sha256::digest(
                                &self.saved[i * PAGE..(i + 1) * PAGE],
                            ));
                        }
                    }
                    b"bind-v1"
                }
                1 if self.command.is_some() => self.command?,
                1 if self.saved.is_empty() => b"plan-v1",
                1 => {
                    req.extend_from_slice(&self.saved);
                    b"pair-v1"
                }
                2 if req[70] == 0 => b"create-v1",
                2 => b"resume-v1",
                _ => return None,
            };
            req[..cmd.len()].copy_from_slice(cmd);
            for &(n, at, v) in &self.edits {
                if self.input == n {
                    req[at] ^= v;
                }
            }
            if self.partial == Some(self.input) {
                req.pop();
            }
            self.pending = req;
            self.input += 1;
        }
        if self.pending.len() < out.len() {
            return None;
        }
        out.copy_from_slice(&self.pending[..out.len()]);
        self.pending.drain(..out.len());
        Some(())
    }
    fn boundary(&mut self) -> bool {
        self.pending.is_empty()
    }
}
fn run(h: &mut Host, d: &mut Disk) -> u8 {
    h.sent.clear();
    h.input = 0;
    h.pending.clear();
    let mut media = Media::new(d).unwrap();
    let _ = attempt(&mut media, h, &mut [[0; PAGE]; 2]);
    h.sent
        .last()
        .filter(|v| v.len() == 256)
        .map_or(255, |v| v[200])
}
fn planned() -> Host {
    let mut h = Host::default();
    let mut d = Disk::default();
    run(&mut h, &mut d);
    assert!(d.writes.is_empty());
    assert_eq!(h.sent.len(), 5);
    assert_eq!(h.sent[2][200], 0);
    h.saved = h.sent[3..].concat();
    assert_eq!(h.saved.len(), 8192);
    h
}
#[test]
fn ram_loss_at_each_boundary() {
    for n in 0..3 {
        let mut h = planned();
        let mut d = Disk {
            stop: Some(n),
            ..Default::default()
        };
        assert_eq!(run(&mut h, &mut d), 2);
        assert_eq!(d.writes.len(), n);
        d.stop = None;
        assert_eq!(run(&mut h, &mut d), 0);
        assert_eq!(h.sent[0][70], [0, 1, 3][n]);
        assert_eq!(h.sent[3][202], 3);
        assert_eq!(d.writes, [70, 102, 2]);
        assert_eq!(run(&mut h, &mut d), 1);
        assert_eq!(d.writes, [70, 102, 2]);
    }
}
#[test]
fn bad_input_never_writes() {
    for bad in [
        (0, 32, 1),
        (0, 255, 1),
        (1, 104, 1),
        (1, 256, 1),
        (1, 8447, 1),
        (2, 0, 1),
        (2, 24, 1),
        (2, 72, 1),
        (2, 200, 1),
    ] {
        let mut h = planned();
        h.edits.push(bad);
        let mut d = Disk::default();
        assert_eq!(run(&mut h, &mut d), 1, "{bad:?}");
        assert!(d.writes.is_empty());
    }
}
#[test]
fn extra_or_partial_content_stops_before_hello() {
    for page in [BASE + 70, BASE + 102, BASE + 2, BASE + 3, 8191, 19] {
        let mut h = planned();
        let mut d = Disk::default();
        d.pages.insert(page, [0; PAGE]);
        assert_eq!(run(&mut h, &mut d), 2);
        assert!(d.writes.is_empty());
    }
}

#[test]
fn select_and_accept_after_loss_of_ram() {
    let mut h = planned();
    let mut d = Disk::default();
    assert_eq!(run(&mut h, &mut d), 0);
    h.command = Some(b"accept-v1");
    assert_eq!(run(&mut h, &mut d), 1);
    h.command = Some(b"select-v1");
    assert_eq!(run(&mut h, &mut d), 0);
    assert_eq!(h.sent.last().unwrap()[202..205], [3, 1, 0]);
    let selected = h.boot.clone();
    assert_eq!(run(&mut h, &mut d), 1);
    assert_eq!(h.boot, selected);
    h.command = Some(b"accept-v1");
    assert_eq!(run(&mut h, &mut d), 0);
    assert_eq!(h.sent.last().unwrap()[202..205], [3, 1, 1]);
    let done = h.boot.clone();
    assert_eq!(run(&mut h, &mut d), 1);
    assert_eq!(h.boot, done);
    assert_eq!(d.writes, [70, 102, 2]);
}

#[test]
fn interrupted_journal_or_dirty_selector_never_retried() {
    let mut h = planned();
    let mut d = Disk::default();
    assert_eq!(run(&mut h, &mut d), 0);
    h.command = Some(b"select-v1");
    assert_eq!(run(&mut h, &mut d), 0);
    h.command = Some(b"accept-v1");
    h.cut_seal = true;
    assert_eq!(run(&mut h, &mut d), 2);
    h.cut_seal = false;
    let broken = h.boot.clone();
    assert_eq!(run(&mut h, &mut d), 2);
    assert_eq!(h.boot, broken);
    let bytes = h.boot.as_mut().unwrap();
    bytes[2 * PAGE..].fill(255);
    bytes[2 * PAGE - 1] = 0;
    assert_eq!(run(&mut h, &mut d), 2);
}

#[test]
fn baseline_synthetic_vectors_and_privacy() {
    use atomfast_gateway::f1_baseline::inspect;
    let mut d = Disk::default();
    let mut m = Media::new(&mut d).unwrap();
    let v = Volume {
        board: *b"BOARD1",
        instance: [b'I'; 24],
        accounting_area: Some([b'C'; 24]),
        binding: Binding {
            medium: [b'M'; 16],
            ..V.binding
        },
    };
    let mut pages = [[0; PAGE]; 2];
    v.prepare(&mut m, &mut [0; DESCRIPTOR], &mut pages[0])
        .unwrap();
    let mut count = [0usize; 2];
    let mut bodies = 0;
    let mut address = 0;
    let result = inspect(&mut m, v, &mut pages, |pass, data| {
        count[pass as usize] += data.len();
        match data.len() {
            128 => assert_eq!(&data[..4], b"F1B1"),
            64 => address = u32::from_le_bytes(data[..4].try_into().unwrap()),
            PAGE => {
                if data.iter().any(|&x| x != 0) {
                    bodies += 1;
                    match address {
                        7675 => assert_eq!(&data[..4], b"M1RT"),
                        7743 | 7775 => {
                            assert_eq!(&data[..4], b"M1ID");
                            assert_eq!(data[185..191], [0; 6]);
                            assert_eq!(data[60..64], [0; 4]);
                        }
                        _ => panic!("unexpected payload at {address}"),
                    }
                }
                assert!(!data.windows(6).any(|w| w == b"BOARD1"));
            }
            _ => panic!(),
        }
        true
    })
    .unwrap();
    assert_eq!(count, [23_337_728; 2]);
    assert_eq!(bodies, 6);
    let hex = |x: Hash| x.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert_eq!(
        hex(result.banks[0]),
        "890a1cf2a863289bb035140a360c7f7bc407074287d6d5950f036d5b017b08cc"
    );
    assert_eq!(
        hex(result.banks[1]),
        "ee224478550934c74f8532673985948d30bdbaa75ce4dff424fe62e00d13bda2"
    );
    assert_eq!(
        hex(result.media),
        "9ce357dffa699713e150a823adf309225056d71187fcef48379889cb946fa614"
    );
    assert_eq!(
        hex(result.projection),
        "ef269b36cb550002859fe87c3a28ecfef4295138a7bf74d8423fb654897ab8ea"
    );
    assert!(atomfast_gateway::f1_baseline::verify(&mut m, v, &mut pages) == Some(result));
}

#[test]
fn baseline_stops_on_nonempty_media_wrong_owner_and_sink_failure() {
    use atomfast_gateway::f1_baseline::{inspect, verify};
    let mut d = Disk::default();
    let mut m = Media::new(&mut d).unwrap();
    let mut pages = [[0; PAGE]; 2];
    V.prepare(&mut m, &mut [0; DESCRIPTOR], &mut pages[0])
        .unwrap();
    assert!(verify(
        &mut m,
        Volume {
            instance: [7; 24],
            ..V
        },
        &mut pages
    )
    .is_none());
    assert!(inspect(&mut m, V, &mut pages, |pass, _| pass == 0).is_none());
    d.pages.insert(8191, [0; PAGE]);
    assert!(verify(&mut Media::new(&mut d).unwrap(), V, &mut pages).is_none());
    assert_eq!(d.writes, [70, 102, 2]);
}

#[test]
fn no_write_after_truncation_or_late_extra_byte() {
    for input in 0..=2 {
        let mut h = planned();
        h.partial = Some(input);
        let mut d = Disk::default();
        run(&mut h, &mut d);
        assert!(d.writes.is_empty());
    }
    for input in [2, 3] {
        let mut h = planned();
        h.late = Some(input);
        let mut d = Disk::default();
        run(&mut h, &mut d);
        assert!(d.writes.is_empty(), "late at {input}");
    }
    let mut h = planned();
    let mut d = Disk::default();
    assert_eq!(run(&mut h, &mut d), 0);
    h.command = Some(b"select-v1");
    h.late = Some(2);
    run(&mut h, &mut d);
    assert!(h.boot.is_none());
}

#[test]
fn short_program_is_confined_to_first_entry_record_and_seal() {
    let mut bad = W;
    bad.slot = Slot::One;
    let entry = otadata::initial(W);
    assert!(short_write(0x10000, &entry, W));
    assert!(!short_write(0x10000, &entry, bad));
    assert!(!short_write(0x11000, &entry, W));
    assert!(!short_write(0x10000, &[0; 32], W));
    assert!(!short_write(log::BASE, &[0; 128], W));
    assert!(!short_write(log::BASE + 128, &[0; 16], W));
    assert!(!short_write(log::BASE + 4096, b"M1UPDATE-COMMIT!", W));
    assert!(!short_write(log::BASE, &[0; 129], W));
}
