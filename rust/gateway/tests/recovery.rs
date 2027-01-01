#![cfg(not(feature = "f1-local"))]
use atomfast_gateway::update::*;

struct Rig {
    journal: Option<Journal>,
    sdk: Selection,
    valid: [Option<Image>; 2],
    writes: u8,
    cut: Option<(u8, bool)>,
}

impl Rig {
    fn new(working: Slot) -> (Self, Image, Image) {
        let w = Image {
            slot: working,
            sha256: [11; 32],
        };
        let c = Image {
            slot: if working == Slot::Zero {
                Slot::One
            } else {
                Slot::Zero
            },
            sha256: [22; 32],
        };
        let mut valid = [None; 2];
        for i in [w, c] {
            valid[i.slot as usize] = Some(i);
        }
        (
            Self {
                journal: Some(Journal {
                    generation: 10,
                    operation: 7,
                    working: w,
                    phase: Phase::Ready(c),
                }),
                sdk: Selection::New(7, c.slot),
                valid,
                writes: 0,
                cut: None,
            },
            w,
            c,
        )
    }
    fn write(&mut self, f: impl FnOnce(&mut Self)) -> bool {
        self.writes += 1;
        if self.cut == Some((self.writes, false)) {
            return false;
        }
        f(self);
        self.cut != Some((self.writes, true))
    }
}

impl Store for Rig {
    fn verified_journal(&self) -> Option<Journal> {
        self.journal
    }
    fn selection(&self) -> Selection {
        self.sdk
    }
    fn verified(&self, i: Image) -> bool {
        self.valid[i.slot as usize] == Some(i)
    }
    fn commit(&mut self, old: Journal, new: Journal) -> bool {
        assert_eq!(self.journal, Some(old));
        assert_eq!(new.generation, old.generation + 1);
        self.write(|s| s.journal = Some(new))
    }
    fn select(&mut self, new: Selection) -> bool {
        let j = self.journal.unwrap();
        match new {
            Selection::Working => assert_eq!(j.phase, Phase::Refused),
            Selection::Pending(_, _) => assert!(matches!(j.phase, Phase::TrialSpent(_))),
            _ => panic!(),
        }
        self.write(|s| s.sdk = new)
    }
}

#[test]
fn cut_before_and_after_each_trial_write() {
    for slot in [Slot::Zero, Slot::One] {
        for n in 1..=2 {
            for after in [false, true] {
                let (mut s, w, c) = Rig::new(slot);
                s.cut = Some((n, after));
                assert_eq!(decide(&mut s), Decision::Hold);
                s.cut = None;
                let mut trials = 0;
                for _ in 0..2 {
                    match decide(&mut s) {
                        Decision::Boot { image, .. } => assert_eq!(image, w),
                        Decision::Trial {
                            image,
                            operation: 7,
                        } => {
                            assert_eq!(image, c);
                            trials += 1;
                        }
                        _ => panic!(),
                    }
                }
                assert_eq!(trials, u8::from(n == 1 && !after));
                assert_eq!(s.journal.unwrap().phase, Phase::Refused);
            }
        }
    }
}

#[test]
fn valid_requires_current_operation_and_exact_candidate() {
    for slot in [Slot::Zero, Slot::One] {
        for sdk in [
            Selection::Unknown,
            Selection::Working,
            Selection::Invalid,
            Selection::Aborted,
            Selection::Valid(6, slot),
            Selection::Pending(7, slot),
            Selection::New(7, slot),
        ] {
            let (mut s, w, c) = Rig::new(slot);
            assert_eq!(
                decide(&mut s),
                Decision::Trial {
                    image: c,
                    operation: 7
                }
            );
            s.sdk = sdk;
            for _ in 0..2 {
                assert_eq!(
                    decide(&mut s),
                    Decision::Boot {
                        image: w,
                        updates_allowed: false
                    }
                );
            }
        }
        for after in [false, true] {
            let (mut s, _, c) = Rig::new(slot);
            assert!(matches!(decide(&mut s), Decision::Trial { .. }));
            s.sdk = Selection::Valid(7, c.slot);
            s.cut = Some((3, after));
            assert_eq!(decide(&mut s), Decision::Hold);
            for _ in 0..2 {
                assert!(matches!(decide(&mut s),Decision::Boot{image,..} if image==c));
            }
        }
    }
}

#[test]
fn recovery_writes_never_reopen_a_trial() {
    for slot in [Slot::Zero, Slot::One] {
        for n in 3..=4 {
            for after in [false, true] {
                let (mut s, w, _) = Rig::new(slot);
                assert!(matches!(decide(&mut s), Decision::Trial { .. }));
                s.cut = Some((n, after));
                assert_eq!(decide(&mut s), Decision::Hold);
                for _ in 0..2 {
                    assert_eq!(
                        decide(&mut s),
                        Decision::Boot {
                            image: w,
                            updates_allowed: false
                        }
                    );
                }
            }
        }
    }
}

#[test]
fn no_implicit_scan_on_damaged_state() {
    let (mut s, w, c) = Rig::new(Slot::One);
    s.valid[c.slot as usize].as_mut().unwrap().sha256[31] ^= 1;
    assert_eq!(
        decide(&mut s),
        Decision::Boot {
            image: w,
            updates_allowed: false
        }
    );
    s.valid[w.slot as usize] = None;
    assert_eq!(decide(&mut s), Decision::Hold);
    let (mut s, _, _) = Rig::new(Slot::Zero);
    s.journal.as_mut().unwrap().generation = u64::MAX;
    assert_eq!(decide(&mut s), Decision::Hold);
    s.journal = None;
    assert_eq!(decide(&mut s), Decision::Hold);
}
