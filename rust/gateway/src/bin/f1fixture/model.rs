use atomfast_gateway::{
    afm_store::{events::Event, status::Binding, Store, DESCRIPTOR},
    manifest::EVENT_DICTIONARY,
    media::{Flash, Media, Partition, PAGE},
    registration::{self, Boot},
    volume::{Volume, FORMAT},
};

use std::collections::BTreeMap;
const ID: [u8; 24] = [5; 24];
const BIND: Binding = Binding {
    target: [7; 24],
    database_generation: 1,
    revision: 1,
    medium: [4; 16],
};
#[derive(Default, Clone)]
struct Ram {
    pages: BTreeMap<u32, Box<[u8]>>,
    cut: u8,
}
impl Flash for &mut Ram {
    type Error = ();
    fn check_s1(&mut self, _: u32, _: Partition) -> Result<(), ()> {
        Ok(())
    }
    fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
        let i = o as usize % PAGE;
        if let Some(x) = self.pages.get(&(p.base + o - i as u32)) {
            b.copy_from_slice(x.get(i..i + b.len()).ok_or(())?)
        } else {
            b.fill(255)
        }
        Ok(())
    }
    fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
        if self.cut == 1 && p.label == "afm1" && matches!(o / 4096, 4667 | 4668) {
            self.cut = 0;
            return Err(());
        }
        self.pages
            .entry(p.base + o)
            .or_insert_with(|| vec![255; PAGE].into_boxed_slice())
            .fill(255);
        Ok(())
    }
    fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
        let dst = self.pages.get_mut(&(p.base + o)).ok_or(())?;
        if dst.len() != b.len() || dst.iter().any(|&b| b != 255) {
            return Err(());
        }
        dst.copy_from_slice(b);
        if self.cut == 2 && b.starts_with(b"M1RT") {
            self.cut = 0;
            return Err(());
        }
        Ok(())
    }
}
fn scratch<const N: usize>() -> Box<[u8; N]> {
    vec![0; N].into_boxed_slice().try_into().unwrap()
}
fn seed() -> Ram {
    let mut chip = Ram::default();
    let mut m = Media::new(&mut chip).unwrap();
    let v = Volume {
        board: [2; 6],
        instance: ID,
        accounting_area: Some([6; 24]),
        binding: BIND,
    };
    let mut p = scratch::<PAGE>();
    let mut d = scratch::<DESCRIPTOR>();
    v.prepare(&mut m, &mut d, &mut p).unwrap();
    let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| r == &*d).unwrap();
    Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    chip
}
fn payload(n: u64) -> [u8; 128] {
    let mut b = [0; 128];
    b[0] = 3;
    b[4] = 3;
    b[8] = 1;
    b[32..56].copy_from_slice(&ID);
    b[56] = 3;
    b[60..68].copy_from_slice(&n.to_le_bytes());
    b[76] = 1;
    b[77] = 12;
    b[80..88].copy_from_slice(&n.to_le_bytes());
    b[88] = 1;
    b[108] = 1;
    b
}
fn event(n: u64, b: &[u8; 128]) -> Event<'_> {
    Event {
        next_seq: n,
        mono_us: 1000000 * ((n - 1) / 60 + 1),
        config_revision: 1,
        dictionary_revision: EVENT_DICTIONARY,
        payload: b,
    }
}
fn verify(b: &[u8; 192], dict: u64) -> bool {
    let n = u64::from_le_bytes(b[8..16].try_into().unwrap());
    dict == EVENT_DICTIONARY
        && n > 0
        && b[64..] == payload(n)
        && b[16..24] == n.to_le_bytes()
        && atomfast_core::event_page::valid(b)
}
fn fill(chip: &mut Ram, limit: u64) {
    let mut m = Media::new(chip).unwrap();
    let mut p = scratch::<PAGE>();
    let mut d = scratch::<DESCRIPTOR>();
    let mut map = scratch::<PAGE>();
    let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| {
        registration::read(r, ID).is_some()
    })
    .unwrap();
    for n in 1..=limit {
        let gen = store.generation();
        let body = payload(n);
        let slot = store
            .append_event(gen, event(n, &body), &mut d, &mut map, &mut p, verify)
            .unwrap();
        assert_eq!(store.generation(), gen + 1);
        assert_eq!(&slot[8..16], &n.to_le_bytes());
        if matches!(n, 2562 | 2563 | 16317 | 16318 | 86400) {
            let total = store.losses(&mut d, &mut p).unwrap();
            assert_eq!(total.events, n - 2562);
            assert_eq!(total.events_without_detail, n.saturating_sub(2562 + 16317));
            let oldest = n - 2561;
            assert_eq!(
                store.event(oldest, &mut d, &mut map, &mut p).unwrap()[64..],
                payload(oldest)
            );
            assert!(store.event(oldest - 1, &mut d, &mut map, &mut p).is_err());
            assert!(store
                .append_event(gen, event(n, &body), &mut d, &mut map, &mut p, verify)
                .is_err());
            assert_eq!(store.generation(), gen + 1);
            println!(
                "F06a {n} retained {oldest}..{n}, displaced {}, summary only {}",
                total.events, total.events_without_detail
            );
        }
    }
}
pub fn ordinary(limit: u64) {
    fill(&mut seed(), limit)
}
#[test]
fn ordinary_long() {
    ordinary(86400)
}

use atomfast_core::afm::Slot;
use atomfast_gateway::afm_store::events::offline::{Evidence, Independent, Witness};

fn slots(chip: &mut Ram) -> Vec<Slot> {
    let mut m = Media::new(chip).unwrap();
    let mut p = scratch::<PAGE>();
    let mut d = scratch::<DESCRIPTOR>();
    let mut map = scratch::<PAGE>();
    let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| {
        registration::read(r, ID).is_some()
    })
    .unwrap();
    (1..=5)
        .map(|n| store.event(n, &mut d, &mut map, &mut p).unwrap())
        .collect()
}
#[derive(Clone, Copy)]
pub enum Case {
    Forward,
    Reverse,
    Stale,
}
fn step(chip: &mut Ram, initial: &[Slot], case: Case, i: usize, copy: Option<usize>, cut: u8) {
    let order = if matches!(case, Case::Stale) {
        [1, 2, 3, 4]
    } else {
        [3, 5, 1, 2]
    };
    let expected = order[i];
    let mut witnesses = Vec::new();
    for j in [if matches!(case, Case::Reverse) { 2 } else { 1 }, 3, 5] {
        if !order[..i].contains(&j) {
            let s = &initial[j - 1];
            witnesses.push(Witness {
                instance: ID,
                target: BIND.target,
                database_generation: if matches!(case, Case::Stale) { 2 } else { 1 },
                revision: 1,
                acknowledged: s,
                restored: (j >= 3).then_some(s),
            });
        }
    }
    let image = initial[expected - 1];
    let reread = image;
    let second = copy.filter(|c| *c == i).map(|_| Independent {
        instance: ID,
        generation: 1,
        before: &image,
        after: &reread,
        closure_checked: true,
    });
    let proof = Evidence {
        acknowledgements: &witnesses,
        copy: second,
    };
    let n = i as u64 + 2563;
    let mut p = scratch::<PAGE>();
    let mut d = scratch::<DESCRIPTOR>();
    let mut map = scratch::<PAGE>();
    let b = payload(n);
    let g = n + 1;
    chip.cut = cut;
    {
        let mut m = Media::new(&mut *chip).unwrap();
        let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| {
            registration::read(r, ID).is_some()
        })
        .unwrap();
        assert_eq!(store.generation(), g);
        let r = store.fixture_append(g, event(n, &b), &mut d, &mut map, &mut p, &proof, verify);
        assert_eq!(r.is_ok(), cut == 0, "append {n}, cut {cut}, {r:?}");
    }
    assert_eq!(chip.cut, 0);
    let mut m = Media::new(&mut *chip).unwrap();
    let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| {
        registration::read(r, ID).is_some()
    })
    .unwrap();
    let applied = cut != 1;
    assert_eq!(store.generation(), g + u64::from(applied));
    assert_eq!(
        store
            .fixture_lookup(n, &mut d, &mut map, &mut p)
            .unwrap()
            .is_some(),
        applied
    );
    assert_eq!(
        store
            .fixture_lookup(expected as u64, &mut d, &mut map, &mut p)
            .unwrap()
            .is_none(),
        applied
    );
    if !applied {
        store
            .fixture_append(g, event(n, &b), &mut d, &mut map, &mut p, &proof, verify)
            .unwrap();
    }
    let committed = store
        .fixture_lookup(n, &mut d, &mut map, &mut p)
        .unwrap()
        .unwrap();
    assert!(verify(&committed, EVENT_DICTIONARY));
    let count = (0..=i)
        .filter(|&j| (matches!(case, Case::Stale) || j >= 2) && copy != Some(j))
        .count();
    assert_eq!(store.losses(&mut d, &mut p).unwrap().events, count as u64);
    let mut confirmed = 0;
    for at in 0..count {
        let x = store.loss(at, &mut d, &mut p).unwrap();
        assert!(x.event());
        if x.flags & atomfast_core::loss::CONFIRMED != 0 {
            confirmed += 1
        }
    }
    let ack = if matches!(case, Case::Reverse) { 2 } else { 1 };
    let expected_ack = (0..=i)
        .filter(|&j| {
            (matches!(case, Case::Stale) || j >= 2)
                && copy != Some(j)
                && [ack, 3, 5].contains(&order[j])
        })
        .count();
    assert_eq!(confirmed, expected_ack);
    // A delayed answer, identical replay and a step with different bytes
    // cannot publish another root or overwrite the retained key.
    for retry in [b, payload(n + 1)] {
        assert!(store
            .fixture_append(
                g,
                event(n, &retry),
                &mut d,
                &mut map,
                &mut p,
                &proof,
                verify
            )
            .is_err());
    }
    assert_eq!(store.generation(), g + 1);
    assert_eq!(
        store.fixture_lookup(n, &mut d, &mut map, &mut p).unwrap(),
        Some(committed)
    );
    assert_eq!(store.losses(&mut d, &mut p).unwrap().events, count as u64);
}
pub fn mixed(case: Case, copy: Option<usize>, cut: u8) {
    let mut chip = seed();
    fill(&mut chip, 2562);
    let initial = slots(&mut chip);
    for i in 0..4 {
        step(&mut chip, &initial, case, i, copy, cut)
    }
}
#[test]
fn mixed_cuts_and_recovery() {
    let mut start = seed();
    fill(&mut start, 2562);
    let initial = slots(&mut start);
    for case in [Case::Forward, Case::Reverse, Case::Stale] {
        for copy in [None, Some(0), Some(1), Some(2), Some(3)] {
            let mut chip = start.clone();
            for i in 0..4 {
                for cut in [1, 2] {
                    step(&mut chip.clone(), &initial, case, i, copy, cut)
                }
                step(&mut chip, &initial, case, i, copy, 0)
            }
        }
    }
}
#[test]
fn one_outage() {
    let mut chip = seed();
    fill(&mut chip, 2563);
    let mut m = Media::new(&mut chip).unwrap();
    let mut p = scratch::<PAGE>();
    let mut d = scratch::<DESCRIPTOR>();
    let mut map = scratch::<PAGE>();
    let mut store = Store::mount(&mut m, FORMAT, ID, &mut p, |r| {
        registration::read(r, ID).is_some()
    })
    .unwrap();
    let first = store.loss(0, &mut d, &mut p).unwrap();
    for n in 2564..=2570 {
        let b = payload(n);
        store
            .append_same_outage(
                store.generation(),
                event(n, &b),
                first.basis,
                &mut d,
                &mut map,
                &mut p,
                verify,
            )
            .unwrap();
    }
    let x = store.loss(0, &mut d, &mut p).unwrap();
    assert_eq!((x.first, x.last(), x.basis), (1, Some(8), first.basis));
    assert!(store.loss(1, &mut d, &mut p).is_err());
    let mut projection = [0; 2944];
    assert!(store
        .f1_loss_projection(&mut d, &mut p, &mut projection)
        .unwrap()
        .is_some());
    assert_eq!(&projection[48..56], &8u64.to_le_bytes());
}
