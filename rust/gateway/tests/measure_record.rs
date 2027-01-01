use atomfast_core::{
    decoder::Sample,
    measure_record::{encode, Binding, Error, Position},
    measurement::{Event, Phase, Plan, Series, Stop},
    raw::Timestamp,
};
use atomfast_gateway::measure_space::{Counts, Group, Key, Space};
const S: u64 = 1_000_000;
fn pos(seq: u64) -> Position {
    Position {
        seq,
        order: seq,
        revision: 1,
        time: Timestamp::Unknown,
    }
}
fn binding() -> Binding {
    let mut instance = [0; 24];
    instance[23] = 1;
    Binding {
        instance,
        stream: 4,
        boot: 7,
        config: 1,
        series: 9,
        plan: 7,
        plan_revision: 1,
        parent: pos(41),
    }
}
fn packet(seq: u64, n: u16) -> Event {
    Event::Packet {
        seq,
        sample: Sample {
            raw: [0; 13],
            flags: 0,
            dose_msv: 0.,
            rate_usvh: 0.5,
            pulses_2s: n,
            cps: f32::from(n) / 2.,
            battery_pct: None,
            temp_c: 0,
        },
    }
}
#[test]
fn transfer_profiles() {
    let docs = include_str!("../../../docs/af08-transfer.md");
    for (variant, t) in [("### A", 5), ("### B", 6)] {
        let text = docs
            .split_once(variant)
            .unwrap()
            .1
            .split("~~~")
            .nth(1)
            .unwrap();
        let hex: String = text.split_whitespace().collect();
        assert_eq!(hex.len(), 1024);
        let expected: Vec<u8> = (0..512)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let key = Key {
            instance: binding().instance,
            dictionary_revision: 1,
        };
        let mut groups = [Group {
            key,
            occupied: Counts::default(),
            promised: Counts::default(),
        }];
        let mut space = Space::open(&mut groups, key).unwrap();
        let plan = Plan {
            stop: Stop::Target {
                min_s: 6,
                max_s: 6,
                epsilon_x100: 3000,
            },
            ..Plan::default()
        };
        let mut s = Series::new(plan, 0, None, space.reserve_plan(&plan).unwrap()).unwrap();
        let mut parts = Vec::new();
        for (seq, start, end) in [(1, 0, 2), (2, 3, t), (3, t + 1, 8)] {
            if seq > 1 {
                let slots = space.reserve_resume(seq - 1).unwrap();
                s.step(start * S, Event::Resume { slots }).unwrap();
            }
            assert!(s.step(start * S + S / 2, packet(seq, 4)).unwrap().accepted);
            let step = s
                .step(end * S, if seq == 3 { Event::Timer } else { Event::Pause })
                .unwrap();
            parts.push(step.segment.unwrap());
            if let Some(a) = step.attempt {
                let mut tail = None;
                let p = encode(
                    binding(),
                    &a,
                    parts.clone(),
                    |i| {
                        assert_eq!(i, 2);
                        Some(pos(42))
                    },
                    |i, r| {
                        assert_eq!(i, 2);
                        tail = Some(*r);
                        true
                    },
                )
                .unwrap();
                let actual = [p, tail.unwrap()].concat();
                for (i, (x, y)) in actual.iter().zip(&expected).enumerate() {
                    assert_eq!(x, y, "{variant} byte {i}")
                }
                assert_eq!(
                    encode(
                        binding(),
                        &a,
                        parts.clone(),
                        |_| Some(pos(42)),
                        |_, _| false
                    ),
                    Err(Error::Output)
                );
                assert_eq!(
                    encode(binding(), &a, parts.clone(), |_| Some(pos(41)), |_, _| true),
                    Err(Error::Binding)
                );
                parts.swap(1, 2);
                assert_eq!(
                    encode(binding(), &a, parts.clone(), |_| Some(pos(42)), |_, _| true),
                    Err(Error::Segment)
                );
                space
                    .settle(
                        Counts {
                            primary: 1,
                            continuation: 1,
                        },
                        Counts {
                            primary: 2,
                            continuation: 0,
                        },
                    )
                    .unwrap();
            }
        }
        assert_eq!(s.phase(), Phase::Complete);
        assert_eq!(space.promised(), Counts::default());
    }
}
#[test]
fn failure_and_zero_are_distinct() {
    for (kind, code) in [(0, 6), (1, 7), (2, 5)] {
        let mut s = Series::new(Plan::default(), 0, None, 3).unwrap();
        if kind != 0 {
            s.step(S, packet(1, 0)).unwrap();
        }
        let step = match kind {
            0 => s.interrupt(),
            1 => s.step(2 * S, Event::Disconnect),
            _ => s.step(2 * S, Event::Stop),
        }
        .unwrap();
        let a = step.attempt.unwrap();
        let p = encode(binding(), &a, step.segment, |_| None, |_, _| false).unwrap();
        assert_eq!(p[80], code);
        assert_eq!(p[61], 0);
        assert_eq!(p[56], if kind == 0 { 0 } else { 14 });
        assert_eq!(p[84] & 1, 0);
        assert_eq!(s.total().packets, 0);
        assert!(s.interrupt().unwrap().attempt.is_none());
    }
}

use atomfast_gateway::measure_session::{
    Error as SessionError,
    Input::{At, Interrupt},
    Session,
};
fn group(used: u32) -> Group {
    Group {
        key: Key {
            instance: binding().instance,
            dictionary_revision: 1,
        },
        occupied: Counts {
            primary: used,
            continuation: 0,
        },
        promised: Counts::default(),
    }
}
#[test]
fn continuous_series_commits_until_actual_exhaustion() {
    let mut rows = [group(3717)];
    let key = rows[0].key;
    let mut space = Space::open(&mut rows, key).unwrap();
    let plan = Plan {
        results: 0,
        stop: Stop::Duration(10),
        ..Plan::default()
    };
    let mut run = Session::start(&mut space, plan, 0, None, |_, _| true).unwrap();
    for i in 1..=3 {
        let step = run
            .apply(&mut space, At(i * 10 * S, packet(i, 0)), |_, g, s| {
                assert_eq!(u64::from(g.occupied.primary), 3717 + i);
                assert!(!s.consumed);
                true
            })
            .unwrap();
        assert_eq!(step.attempt.unwrap().counts.packets, u64::from(i != 1));
        if i != 3 {
            assert_eq!(run.series().phase(), Phase::Active);
            assert!(
                run.apply(&mut space, At(i * 10 * S, packet(i, 0)), |_, _, _| true)
                    .unwrap()
                    .accepted
            );
        }
    }
    assert_eq!(run.series().phase(), Phase::JournalFull);
    assert_eq!(rows[0], group(3720));
}
#[test]
fn failed_publication_preserves_paused_attempt_and_promises() {
    let mut rows = [group(0)];
    let key = rows[0].key;
    let mut space = Space::open(&mut rows, key).unwrap();
    assert_eq!(
        Session::start(&mut space, Plan::default(), 0, None, |_, _| false),
        Err(SessionError::Publish)
    );
    assert_eq!(space.promised(), Counts::default());
    let mut run = Session::start(&mut space, Plan::default(), 0, None, |_, _| true).unwrap();
    run.apply(&mut space, At(S, packet(1, 4)), |_, _, _| true)
        .unwrap();
    run.apply(&mut space, At(2 * S, Event::Pause), |_, _, _| true)
        .unwrap();
    let paused = run;
    let resume = At(3 * S, Event::Resume { slots: u32::MAX });
    assert_eq!(
        run.apply(&mut space, resume, |_, _, _| false),
        Err(SessionError::Publish)
    );
    assert_eq!(run, paused);
    assert_eq!(space.promised().continuation, 0);
    run.apply(&mut space, resume, |_, _, _| true).unwrap();
    assert_eq!(space.promised().continuation, 1);
    let failed = run;
    assert_eq!(
        run.apply(&mut space, Interrupt, |_, _, _| false),
        Err(SessionError::Publish)
    );
    assert_eq!(run, failed);
    let out = run.apply(&mut space, Interrupt, |_, _, _| true).unwrap();
    let a = out.attempt.unwrap();
    assert!(!a.valid && a.paused && a.partial);
    assert_eq!((a.end_us, a.segments, a.counts.pulses), (3 * S, 2, 4));
    assert_eq!(run.series().phase(), Phase::Interrupted);
    assert_eq!(
        run.apply(&mut space, Interrupt, |_, _, _| panic!()),
        Err(SessionError::State)
    );
    assert_eq!(
        rows[0].occupied,
        Counts {
            primary: 1,
            continuation: 1
        }
    );
    assert_eq!(rows[0].promised, Counts::default());
}
