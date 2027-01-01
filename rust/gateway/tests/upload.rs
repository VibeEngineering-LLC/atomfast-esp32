use atomfast_gateway::update::{upload::*, Image, Slot};
use sha2::{Digest, Sha256};
const ID: Session = Session {
    boot: 1,
    client: 2,
    operation: 3,
};
fn block(n: usize) -> [u8; 4096] {
    let mut b = [n as u8; 4096];
    if n == 0 {
        b[0] = 0xe9;
        b[1] = 1;
        b[28..32].copy_from_slice(&512u32.to_le_bytes());
        b[32..36].copy_from_slice(&0xabcd5432u32.to_le_bytes());
        b[80..92].copy_from_slice(PROFILE.as_bytes());
        b[288..296].copy_from_slice(if cfg!(feature = "f1") {
            b"F1CP\x01\0\0\x01"
        } else {
            b"M1CP\x01\0\0\x01"
        });
        b[296..328].fill(2);
        b[328..360].fill(41);
        b[360..392].fill(51);
        b[392] = 1;
        b[396] = 12;
        for i in 0..12 {
            let mask = mask(i) as u8;
            b[400 + i * 8] = mask;
            b[404 + i * 8] = mask;
        }
    }
    b
}
fn mask(i: usize) -> u32 {
    if cfg!(feature = "f1") && matches!(i, 3 | 8 | 10 | 11) {
        0
    } else if matches!(i, 6 | 10 | 11) {
        2
    } else {
        1
    }
}
#[derive(Default)]
struct Check(usize, bool);
impl Verifier for Check {
    fn feed(&mut self, n: usize, _: &[u8; 4096]) -> bool {
        assert_eq!(n, self.0);
        self.0 += 1;
        true
    }
    fn authenticate(self, _: Session, slot: Slot) -> Option<Authenticated> {
        (self.0 == 17 && !self.1).then(|| evidence(slot, &block(0)))
    }
}

fn evidence(slot: Slot, first: &[u8; BLOCK]) -> Authenticated {
    let mut sha = Sha256::new();
    sha.update(first);
    for n in 1..17 {
        sha.update(block(n));
    }
    let mut working_prefix = [0; 544];
    working_prefix.copy_from_slice(&block(0)[..544]);
    working_prefix[296..328].fill(1);
    Authenticated {
        pinned_sha256: sha.finalize().into(),
        working: Image {
            slot,
            sha256: [7; 32],
        },
        working_bytes: 17 * BLOCK,
        working_prefix,
        observed: core::array::from_fn(|i| Some(mask(i))),
        database: Some(!cfg!(feature = "f1")),
        service: Some(!cfg!(feature = "f1")),
        modes: Some(true),
        rollback: Some(true),
    }
}
fn ready(table: &mut [[u8; 32]]) -> Checked<'_> {
    let mut pass = First::new(ID, Slot::Zero, 17 * 4096, table, Check::default()).unwrap();
    for n in 0..17 {
        pass.accept(ID, n, &block(n)).unwrap();
    }
    pass.finish().unwrap()
}
#[derive(Default)]
struct Target {
    events: Vec<&'static str>,
    data: Vec<[u8; 4096]>,
    reads: usize,
    deny: bool,
    cut: bool,
    bad: bool,
    reverse: bool,
    fail: u8,
    wrong_metadata: bool,
}
impl Destination for Target {
    fn replay_matches(&mut self, p: &Proposal, working: Image) -> bool {
        assert_eq!(working.slot, p.working);
        assert_eq!(working.sha256, [7; 32]);
        !self.wrong_metadata
    }
    fn authorize_once(&mut self, p: &Proposal) -> bool {
        assert_eq!(p.session, ID);
        self.events.push("confirm");
        !self.deny
    }
    fn publish_started(&mut self, _: &Proposal) -> bool {
        self.events.push("B");
        !self.cut
    }
    fn erase(&mut self, slot: Slot) -> bool {
        assert_eq!(slot, if self.reverse { Slot::Zero } else { Slot::One });
        self.events.push("erase");
        self.fail != 1
    }
    fn write(&mut self, slot: Slot, n: usize, b: &[u8; 4096]) -> bool {
        assert_eq!(slot, if self.reverse { Slot::Zero } else { Slot::One });
        assert_eq!(n, self.data.len());
        self.data.push(*b);
        self.fail != 2
    }
    fn read(&mut self, slot: Slot, n: usize, b: &mut [u8; 4096]) -> bool {
        assert_eq!(slot, if self.reverse { Slot::Zero } else { Slot::One });
        assert_eq!(n, self.reads);
        *b = self.data[n];
        self.reads += 1;
        if self.bad {
            b[1] ^= 1
        }
        self.fail != 3
    }
    fn publish_ready(&mut self, _: &Proposal) -> bool {
        assert_eq!(self.reads, 17);
        self.events.push("R");
        self.fail != 4
    }
    fn select_new(&mut self, _: &Proposal) -> bool {
        self.events.push("NEW");
        self.fail != 5
    }
}
#[test]
fn bounds_and_signature_sector() {
    let mut table = vec![[0; 32]; 1265];
    for size in [0, 4096, 65536, 69633, 5181441, 5246976, usize::MAX] {
        assert!(First::new(ID, Slot::One, size, &mut table, Check::default()).is_err());
    }
    assert!(First::new(ID, Slot::One, 5181440, &mut table[..1264], Check::default()).is_err());
    assert!(First::new(ID, Slot::One, 5181440, &mut table, Check::default()).is_ok());
    let mut hash = Sha256::new();
    for n in 0..17 {
        hash.update(block(n))
    }
    let checked = ready(&mut table);
    assert_eq!(
        checked.proposal().candidate,
        Image {
            slot: Slot::One,
            sha256: hash.finalize().into()
        }
    );
    assert_eq!(table[16][..], Sha256::digest(block(16))[..]);
}
#[test]
fn invalid_first_pass_cannot_issue_confirmation() {
    for mode in 0..5 {
        let mut table = [[0; 32]; 17];
        let mut pass = First::new(ID, Slot::One, 69632, &mut table, Check(0, mode == 0)).unwrap();
        for n in 0..17 {
            if n == 16 && mode == 1 {
                break;
            }
            let mut b = block(n);
            if n == 0 && mode == 2 {
                b[111] = 1
            }
            if n == 0 && mode == 3 {
                b[80] = 0
            }
            let sender = if mode == 4 && n == 1 {
                Session { client: 5, ..ID }
            } else {
                ID
            };
            if pass.accept(sender, n, &b).is_err() {
                assert!(pass.accept(ID, n, &block(n)).is_err());
                break;
            }
        }
        assert!(pass.finish().is_err());
    }
}
#[test]
fn confirmation_bound_and_started_must_be_durable_before_erase() {
    for mode in 0..6 {
        let mut table = [[0; 32]; 17];
        let checked = ready(&mut table);
        let mut claim = checked.proposal();
        let mut dest = Target::default();
        match mode {
            0 => claim.session.boot += 1,
            1 => claim.session.client += 1,
            2 => claim.session.operation += 1,
            3 => claim.candidate.sha256[0] ^= 1,
            4 => dest.deny = true,
            _ => dest.cut = true,
        }
        if mode == 5 {
            let mut pass = checked.confirm(claim, &mut dest).unwrap();
            assert_eq!(pass.accept(ID, 0, &block(0)), Err(Error::Journal));
            assert_eq!(pass.accept(ID, 0, &block(0)), Err(Error::Sequence));
        } else {
            assert!(checked.confirm(claim, &mut dest).is_err());
        }
        assert!(!dest.events.contains(&"erase"));
    }
}
#[test]
fn every_block_checked_before_write_and_all_reread_before_selection() {
    for mode in 0..9 {
        let mut table = [[0; 32]; 17];
        let checked = ready(&mut table);
        let claim = checked.proposal();
        let mut dest = Target {
            bad: mode == 6,
            ..Default::default()
        };
        let mut pass = checked.confirm(claim, &mut dest).unwrap();
        for n in 0..17 {
            if mode == 5 && n == 16 {
                break;
            }
            let mut b = block(n);
            if mode == 1 && n == 16 {
                b[4095] ^= 1
            }
            let sender = if mode == 2 && n == 16 {
                Session { client: 5, ..ID }
            } else {
                ID
            };
            let idx = if mode == 3 && n == 16 { 15 } else { n };
            let len = if mode == 4 && n == 16 { 4095 } else { 4096 };
            if pass.accept(sender, idx, &b[..len]).is_err() {
                assert_eq!(n, 16);
                assert!(pass.accept(ID, 16, &block(16)).is_err());
                break;
            }
        }
        if mode == 8 {
            assert!(pass.accept(ID, 17, &block(17)).is_err())
        }
        assert_eq!(
            pass.finish(Check(0, mode == 7), &mut [0; 4096]).is_ok(),
            mode == 0
        );
        assert_eq!(
            dest.data.len(),
            if (1..=5).contains(&mode) { 16 } else { 17 }
        );
        if mode == 0 {
            assert_eq!(dest.events, ["confirm", "B", "erase", "R", "NEW"])
        } else {
            assert_eq!(dest.events, ["confirm", "B", "erase"])
        }
    }
}

#[test]
fn reverse_update_stops_at_each_failed_device_step() {
    for fail in 0..=5 {
        let mut table = [[0; 32]; 17];
        let mut first = First::new(ID, Slot::One, 69632, &mut table, Check::default()).unwrap();
        for n in 0..17 {
            first.accept(ID, n, &block(n)).unwrap()
        }
        let checked = first.finish().unwrap();
        let claim = checked.proposal();
        assert_eq!(claim.candidate.slot, Slot::Zero);
        let mut dest = Target {
            reverse: true,
            fail,
            ..Default::default()
        };
        let result = (|| {
            let mut second = checked.confirm(claim, &mut dest)?;
            for n in 0..17 {
                second.accept(ID, n, &block(n))?;
            }
            second.finish(Check::default(), &mut [0; 4096])
        })();
        assert_eq!(
            result,
            match fail {
                0 => Ok(()),
                1..=3 => Err(Error::Storage),
                4 => Err(Error::Journal),
                _ => Err(Error::Selection),
            }
        );
        assert_eq!(dest.events.contains(&"NEW"), matches!(fail, 0 | 5));
        assert_eq!(dest.events.contains(&"R"), matches!(fail, 0 | 4 | 5));
        assert_eq!(
            dest.reads,
            match fail {
                1 | 2 => 0,
                3 => 1,
                _ => 17,
            }
        );
    }
}

#[test]
fn missing_descriptor_stops_before_confirmation() {
    let mut table = [[0; 32]; 17];
    let mut first = block(0);
    first[288..544].fill(0);
    let mut pass = First::new(
        ID,
        Slot::Zero,
        17 * BLOCK,
        &mut table,
        Probe(evidence(Slot::Zero, &first), 0),
    )
    .unwrap();
    for n in 0..17 {
        let mut b = block(n);
        if n == 0 {
            b[288..544].fill(0);
        }
        pass.accept(ID, n, &b).unwrap();
    }
    assert!(matches!(pass.finish(), Err(Error::Verification)));
}

#[test]
fn no_erase_for_missing_or_replaced_first_replay_block() {
    for missing in [true, false] {
        let mut table = [[0; 32]; 17];
        let checked = ready(&mut table);
        let claim = checked.proposal();
        let mut dest = Target::default();
        {
            let mut pass = checked.confirm(claim, &mut dest).unwrap();
            if !missing {
                let mut b = block(0);
                b[4095] ^= 1;
                assert_eq!(pass.accept(ID, 0, &b), Err(Error::Verification));
                assert_eq!(pass.accept(ID, 0, &block(0)), Err(Error::Sequence));
            }
        }
        assert!(!dest.events.contains(&"erase"));
        assert!(dest.data.is_empty());
    }
}

struct Probe(Authenticated, usize);
impl Verifier for Probe {
    fn feed(&mut self, n: usize, _: &[u8; BLOCK]) -> bool {
        assert_eq!(n, self.1);
        self.1 += 1;
        true
    }
    fn authenticate(self, _: Session, _: Slot) -> Option<Authenticated> {
        assert_eq!(self.1, 17);
        Some(self.0)
    }
}
fn first_pass<'a>(
    table: &'a mut [[u8; 32]],
    b: &[u8; BLOCK],
    evidence: Authenticated,
) -> Result<Checked<'a>, Error> {
    let mut pass = First::new(ID, Slot::Zero, 17 * BLOCK, table, Probe(evidence, 0))?;
    pass.accept(ID, 0, b)?;
    for n in 1..17 {
        pass.accept(ID, n, &block(n))?;
    }
    pass.finish()
}
#[test]
fn reject_signed_candidate_even_with_matching_pin() {
    for offset in [0, 1, 32, 80, 111, 288, 292, 328, 360, 392, 396, 496, 543] {
        let mut b = block(0);
        b[offset] ^= 1;
        assert!(
            matches!(
                first_pass(&mut [[0; 32]; 17], &b, evidence(Slot::Zero, &b)),
                Err(Error::Verification)
            ),
            "{offset}"
        );
    }
    for size in [0u32, 256, 508, 511, 513, 65536, u32::MAX] {
        let mut b = block(0);
        b[28..32].copy_from_slice(&size.to_le_bytes());
        assert!(
            matches!(
                first_pass(&mut [[0; 32]; 17], &b, evidence(Slot::Zero, &b)),
                Err(Error::Verification)
            ),
            "{size}"
        );
    }
    for i in 0..12 {
        for mask in [3, 4] {
            let mut b = block(0);
            b[400 + i * 8] = mask;
            b[404 + i * 8] ^= 3;
            assert!(
                matches!(
                    first_pass(&mut [[0; 32]; 17], &b, evidence(Slot::Zero, &b)),
                    Err(Error::Verification)
                ),
                "{i}"
            );
        }
    }
}
fn denied_on_each_pass(change: impl Fn(&mut Authenticated)) {
    let mut table = [[0; 32]; 17];
    let mut dest = Target::default();
    let mut facts = evidence(Slot::Zero, &block(0));
    change(&mut facts);
    let result = first_pass(&mut table, &block(0), facts).and_then(|checked| {
        let p = checked.proposal();
        checked.confirm(p, &mut dest)?.accept(ID, 0, &block(0))
    });
    assert_eq!(result, Err(Error::Verification));
    assert!(dest.events.is_empty() && dest.data.is_empty());
    let checked = ready(&mut table);
    let claim = checked.proposal();
    let mut pass = checked.confirm(claim, &mut dest).unwrap();
    for n in 0..17 {
        pass.accept(ID, n, &block(n)).unwrap();
    }
    let mut facts = evidence(Slot::Zero, &block(0));
    change(&mut facts);
    assert_eq!(
        pass.finish(Probe(facts, 0), &mut [0; BLOCK]),
        Err(Error::Verification)
    );
    assert_eq!(dest.reads, 17);
    assert_eq!(dest.events, ["confirm", "B", "erase"]);
}
#[test]
fn require_fresh_compatible_working_image_inventory_and_server_on_both_passes() {
    for v in [None, Some(false)] {
        let wrong_presence = v.map(|_| cfg!(feature = "f1"));
        denied_on_each_pass(|e| e.database = wrong_presence);
        denied_on_each_pass(|e| e.service = wrong_presence);
        denied_on_each_pass(|e| e.modes = v);
        denied_on_each_pass(|e| e.rollback = v);
    }
    for i in 0..12 {
        for mask in [None, Some(4), Some(3)] {
            denied_on_each_pass(|e| e.observed[i] = mask);
        }
        denied_on_each_pass(|e| {
            e.working_prefix[400 + 8 * i] = 3;
            e.working_prefix[404 + 8 * i] ^= 3;
        });
    }
    denied_on_each_pass(|e| e.working.slot = Slot::One);
    denied_on_each_pass(|e| e.working_bytes = BLOCK);
    denied_on_each_pass(|e| e.pinned_sha256[31] ^= 1);
    for offset in [28, 80, 288, 328, 360, 543] {
        denied_on_each_pass(|e| e.working_prefix[offset] ^= 1);
    }
}
#[test]
fn replay_metadata_denial_is_terminal_without_journal_or_write() {
    let mut table = [[0; 32]; 17];
    let checked = ready(&mut table);
    let claim = checked.proposal();
    let mut dest = Target {
        wrong_metadata: true,
        ..Default::default()
    };
    let mut pass = checked.confirm(claim, &mut dest).unwrap();
    assert_eq!(pass.accept(ID, 0, &block(0)), Err(Error::Denied));
    assert_eq!(pass.accept(ID, 0, &block(0)), Err(Error::Sequence));
    assert_eq!(
        pass.finish(Check::default(), &mut [0; BLOCK]),
        Err(Error::Sequence)
    );
    assert_eq!(dest.events, ["confirm"]);
    assert!(dest.data.is_empty());
}

#[test]
fn changed_working_hash_after_write_blocks_ready_and_selection() {
    let mut table = [[0; 32]; 17];
    let checked = ready(&mut table);
    let claim = checked.proposal();
    let mut dest = Target::default();
    let mut pass = checked.confirm(claim, &mut dest).unwrap();
    for n in 0..17 {
        pass.accept(ID, n, &block(n)).unwrap();
    }
    let mut facts = evidence(Slot::Zero, &block(0));
    facts.working.sha256[31] ^= 1;
    assert_eq!(
        pass.finish(Probe(facts, 0), &mut [0; BLOCK]),
        Err(Error::Verification)
    );
    assert_eq!(dest.reads, 17);
    assert_eq!(dest.events, ["confirm", "B", "erase"]);
}
