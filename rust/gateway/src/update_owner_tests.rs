use super::*;
use crate::update::{
    upload::{Authenticated, Session},
    Journal,
};
use core::cell::Cell;
use sha2::{Digest, Sha256};
use std::vec::Vec;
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
        b[80..92].copy_from_slice(b"af-m1-s1-n32");
        b[288..296].copy_from_slice(b"M1CP\x01\0\0\x01");
        b[296..328].fill(2);
        b[328..360].fill(41);
        b[360..392].fill(51);
        b[392] = 1;
        b[396] = 12;
        for i in 0..12 {
            let mask = if matches!(i, 6 | 10 | 11) { 2 } else { 1 };
            b[400 + i * 8] = mask;
            b[404 + i * 8] = mask;
        }
    }
    b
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
        observed: core::array::from_fn(|i| Some(if matches!(i, 6 | 10 | 11) { 2 } else { 1 })),
        database: Some(true),
        service: Some(true),
        modes: Some(true),
        rollback: Some(true),
    }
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
const ASSET: Asset<'static> = Asset {
    repository: "user/dist",
    release: 1,
    asset: 2,
    name: "s.bin",
};
pub(crate) const SOURCES: [Origin<'static>; 3] = [
    Origin::File(7),
    Origin::Blob(8, ASSET),
    Origin::Board(ASSET),
];
pub(crate) fn binding(origin: Origin<'static>) -> Binding<'static> {
    let f = evidence(Slot::Zero, &block(0));
    Binding {
        origin,
        epoch: 1,
        pin: Pin {
            selection: Proposal {
                session: ID,
                working: Slot::Zero,
                candidate: Image {
                    slot: Slot::One,
                    sha256: f.pinned_sha256,
                },
                bytes: 17 * BLOCK,
            },
            selected_at: Journal {
                phase: Phase::Accepted,
                working: f.working,
                generation: 1,
                operation: 0,
            },
            working_bytes: 17 * BLOCK,
            loader_bytes: 4100,
        },
    }
}
struct Model<'a> {
    live: &'a Cell<Option<Binding<'static>>>,
    fault: &'a Cell<u8>,
    reserved: bool,
}
impl Facts for Model<'_> {
    fn reserve(&mut self, _: Binding<'_>) -> bool {
        !core::mem::replace(&mut self.reserved, true)
    }
    fn current(&self) -> Option<Binding<'_>> {
        self.live.get()
    }
    fn conditions(&self, _: Binding<'_>) -> Option<Conditions> {
        let f = self.fault.get();
        (f != 1).then_some(Conditions {
            wifi: f != 2,
            resources: f != 3,
            repeatable: f != 4,
            second_available: f != 5,
            working_agrees: f != 6,
        })
    }
    fn inventory<'a>(&'a self, mut b: Binding<'a>) -> Option<(Report, Checks<'a>)> {
        let f = self.fault.get();
        let mut observed = evidence(Slot::Zero, &block(0)).observed;
        if f == 8 {
            observed[0] = Some(2);
        } else if (13..=15).contains(&f) {
            observed[usize::from(f - 13) + 9] = Some(0);
        }
        if f == 16 {
            b.epoch += 1;
        }
        let mut rows = [observed[10], observed[11]];
        if matches!(f, 9 | 10) {
            rows[usize::from(f - 9)] = None;
        }
        (f != 7).then_some((
            Report::fixture(observed),
            Checks {
                contracts: crate::contract_evidence::Evidence::fixture(b, rows),
                modes: f != 11,
                rollback: f != 12,
            },
        ))
    }
}
struct Feed(u8, Binding<'static>);
impl Transfer for Feed {
    fn send(
        &mut self,
        accept: &mut dyn FnMut(Binding<'_>, usize, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for n in 0..17 {
            if self.0 == 1 || self.0 == 2 && n == 8 {
                return Err(Error::Sequence);
            }
            let mut b = block(n);
            if self.0 == 3 && n == 0 || self.0 == 4 && n == 16 {
                b[0] ^= 1
            }
            accept(self.1, n, &b)?;
        }
        if self.0 == 5 {
            return Err(Error::Sequence);
        }
        Ok(())
    }
}
#[test]
fn three_channels_one_confirmation_and_no_restart() {
    for source in SOURCES {
        for fault in 0..=15 {
            let b = binding(source);
            let live = Cell::new(Some(b));
            let fail = Cell::new(0);
            let mut facts = Model {
                live: &live,
                fault: &fail,
                reserved: false,
            };
            let mut table = [[0; 32]; 17];
            let mut target = Target::default();
            let mut op = Operation::select(&mut facts, b).unwrap();
            let claim = Consent {
                binding: b,
                external_power: true,
            };
            assert_eq!(op.status(), Status::Selected);
            op.check(&mut table, &mut Feed(0, b), |o, pass| {
                assert!(o.current() == Some(b.pin));
                pass.run(Check::default())
            })
            .unwrap();
            assert_eq!(op.status(), Status::Checked);
            assert_eq!(op.status(), Status::Checked);
            assert!(target.events.is_empty());
            fail.set(fault);
            let result = op.confirm(claim, &mut target, &mut Feed(0, b), |o, pass| {
                assert!(o.current() == Some(b.pin));
                pass.finish(Check::default(), &mut [0; BLOCK])
            });
            if fault == 0 {
                assert_eq!(result, Ok(()));
                assert_eq!(op.status(), Status::SelectedForTrial);
                assert_eq!(target.events, ["confirm", "B", "erase", "R", "NEW"]);
            } else {
                assert!(result.is_err());
                assert!(!target.events.contains(&"B"));
                assert_eq!(op.status(), Status::Closed);
            }
            let count = target.events.len();
            assert!(op
                .confirm(claim, &mut target, &mut Feed(0, b), |_, _| panic!())
                .is_err());
            assert_eq!(count, target.events.len());
            drop(op);
            assert!(Operation::select(&mut facts, b).is_err());
        }
    }
}
#[test]
fn both_streams_must_complete_and_readback_must_authenticate() {
    for source in SOURCES {
        for first in [true, false] {
            for defect in 1..=8 {
                let b = binding(source);
                let live = Cell::new(Some(b));
                let fail = Cell::new(0);
                let mut facts = Model {
                    live: &live,
                    fault: &fail,
                    reserved: false,
                };
                let mut table = [[0; 32]; 17];
                let mut target = Target {
                    bad: defect == 7,
                    fail: if defect == 8 { 5 } else { 0 },
                    ..Target::default()
                };
                let mut op = Operation::select(&mut facts, b).unwrap();
                let check = op.check(
                    &mut table,
                    &mut Feed(if first { defect } else { 0 }, b),
                    |_, pass| pass.run(Check(0, first && defect >= 6)),
                );
                if first {
                    assert!(check.is_err());
                    assert!(target.events.is_empty())
                } else {
                    check.unwrap();
                    let r = op.confirm(
                        Consent {
                            binding: b,
                            external_power: true,
                        },
                        &mut target,
                        &mut Feed(defect, b),
                        |_, pass| pass.finish(Check(0, defect == 6), &mut [0; BLOCK]),
                    );
                    assert!(r.is_err());
                    assert_eq!(target.events.contains(&"erase"), !matches!(defect, 1 | 3));
                    assert_eq!(target.events.contains(&"NEW"), defect == 8);
                }
                assert_eq!(op.status(), Status::Closed);
            }
        }
    }
}
#[test]
fn consent_and_live_binding_are_exact_and_cannot_be_restored() {
    let b = binding(Origin::Blob(8, ASSET));
    for change in 0..=18 {
        for live_change in [false, true] {
            let live = Cell::new(Some(b));
            let fail = Cell::new(0);
            let mut facts = Model {
                live: &live,
                fault: &fail,
                reserved: false,
            };
            let mut table = [[0; 32]; 17];
            let mut target = Target::default();
            let mut op = Operation::select(&mut facts, b).unwrap();
            op.check(&mut table, &mut Feed(0, b), |_, pass| {
                pass.run(Check::default())
            })
            .unwrap();
            let mut alt = b;
            match change {
                0 => op.cancel(),
                1 => live.set(None),
                2 => alt.epoch += 1,
                3 => alt.origin = Origin::File(8),
                4 => alt.origin = Origin::Board(ASSET),
                5 => alt.origin = Origin::Blob(9, ASSET),
                6 => {
                    alt.origin = Origin::Blob(
                        8,
                        Asset {
                            release: 2,
                            ..ASSET
                        },
                    )
                }
                7 => alt.origin = Origin::Blob(8, Asset { asset: 3, ..ASSET }),
                8 => {
                    alt.origin = Origin::Blob(
                        8,
                        Asset {
                            name: "alt",
                            ..ASSET
                        },
                    )
                }
                9 => {
                    alt.origin = Origin::Blob(
                        8,
                        Asset {
                            repository: "fork/dist",
                            ..ASSET
                        },
                    )
                }
                10 => alt.pin.selection.session.boot += 1,
                11 => alt.pin.selection.session.client += 1,
                12 => alt.pin.selection.session.operation += 1,
                13 => alt.pin.selection.bytes += 65536,
                14 => alt.pin.selection.candidate.sha256[0] ^= 1,
                15 => alt.pin.selected_at.working.sha256[0] ^= 1,
                16 => alt.pin.selected_at.generation += 1,
                17 => alt.pin.working_bytes += 65536,
                _ => {}
            }
            if live_change && change > 1 {
                live.set(Some(alt));
                alt = b;
            }
            assert!(op
                .confirm(
                    Consent {
                        binding: alt,
                        external_power: change != 18
                    },
                    &mut target,
                    &mut Feed(0, b),
                    |_, _| panic!()
                )
                .is_err());
            live.set(Some(b));
            assert_eq!(op.status(), Status::Closed);
            assert!(target.events.is_empty());
        }
    }
}
struct Switch<'a>(&'a Cell<Option<Binding<'static>>>, usize);
impl Transfer for Switch<'_> {
    fn send(
        &mut self,
        accept: &mut dyn FnMut(Binding<'_>, usize, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for n in 0..17 {
            if n == self.1 {
                self.0.set(None)
            }
            let pin = binding(Origin::File(7));
            accept(pin, n, &block(n))?;
        }
        Ok(())
    }
}
#[test]
fn access_revoked_during_transfer_is_terminal() {
    for first in [true, false] {
        for n in [0, 16] {
            let b = binding(Origin::File(7));
            let live = Cell::new(Some(b));
            let fail = Cell::new(0);
            let mut facts = Model {
                live: &live,
                fault: &fail,
                reserved: false,
            };
            let mut table = [[0; 32]; 17];
            let mut target = Target::default();
            let mut op = Operation::select(&mut facts, b).unwrap();
            let mut lost = Switch(&live, n);
            if first {
                assert!(op
                    .check(&mut table, &mut lost, |_, pass| pass.run(Check::default()))
                    .is_err());
            } else {
                op.check(&mut table, &mut Feed(0, b), |_, pass| {
                    pass.run(Check::default())
                })
                .unwrap();
                assert!(op
                    .confirm(
                        Consent {
                            binding: b,
                            external_power: true
                        },
                        &mut target,
                        &mut lost,
                        |_, _| panic!()
                    )
                    .is_err());
            }
            assert_eq!(op.status(), Status::Closed);
            assert_eq!(target.events.contains(&"B"), !first && n != 0);
            assert!(!target.events.contains(&"NEW"));
        }
    }
}
#[test]
fn identical_bytes_on_another_response_do_not_match_selection() {
    for source in SOURCES {
        for first in [true, false] {
            let b = binding(source);
            let mut other = b;
            other.origin = match source {
                Origin::File(i) => Origin::File(i + 1),
                Origin::Blob(i, a) => Origin::Blob(i + 1, a),
                Origin::Board(a) => Origin::Board(Asset {
                    asset: a.asset + 1,
                    ..a
                }),
            };
            let live = Cell::new(Some(b));
            let fail = Cell::new(0);
            let mut facts = Model {
                live: &live,
                fault: &fail,
                reserved: false,
            };
            let mut table = [[0; 32]; 17];
            let mut target = Target::default();
            let mut op = Operation::select(&mut facts, b).unwrap();
            let check = op.check(
                &mut table,
                &mut Feed(0, if first { other } else { b }),
                |_, pass| pass.run(Check::default()),
            );
            if first {
                assert!(check.is_err());
            } else {
                check.unwrap();
                assert!(op
                    .confirm(
                        Consent {
                            binding: b,
                            external_power: true
                        },
                        &mut target,
                        &mut Feed(0, other),
                        |_, pass| pass.finish(Check::default(), &mut [0; BLOCK])
                    )
                    .is_err());
            }
            assert_eq!(op.status(), Status::Closed);
            assert!(!target.events.contains(&"B"));
        }
    }
}

#[test]
fn active_journal_and_both_contracts_cannot_be_vacant_or_stale() {
    let b = binding(SOURCES[0]);
    let live = Cell::new(Some(b));
    let fault = Cell::new(0);
    let facts = Model {
        live: &live,
        fault: &fault,
        reserved: false,
    };
    let watch = Watch { facts: &facts, b };
    assert!(watch.inventory().is_some());
    for n in 13..=16 {
        fault.set(n);
        assert!(watch.inventory().is_none(), "fault {n}");
    }
}
