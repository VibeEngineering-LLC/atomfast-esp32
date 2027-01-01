use atomfast_gateway::supervisor::{Decision, Monitor, Phase, Prior, Unit};
const S: u64 = 1_000_000;
#[test]
fn ready_without_input_and_one_stuck_owner_never_restart() {
    for blocked in 0..3 {
        let mut m = Monitor::new(9, 0, [0; 3], Prior::Clear);
        for t in 1..=65u64 {
            let mut counters = [t as u32; 3];
            counters[blocked] = 0;
            let r = m.sample(t * S, counters).unwrap();
            assert_eq!(r.decision, Decision::Continue);
            for (i, job) in r.local.iter().enumerate() {
                assert_eq!(job.is_some(), i == blocked && t == 10);
                if let Some(job) = job {
                    assert_eq!(job.unit, Unit::ALL[i]);
                    assert!(m.failed(*job));
                    assert!(!m.failed(*job));
                }
            }
        }
        let report = m.sample(66 * S, [66; 3]).unwrap();
        assert_eq!(report.recovered[blocked], Some((0, 66 * S)));
        assert_eq!(m.phase(Unit::ALL[blocked]), Phase::Ready);
    }
}
#[test]
fn requires_three_current_failures_and_thirty_seconds_in_common() {
    let mut m = Monitor::new(1, 0, [0; 3], Prior::Clear);
    let mut old = None;
    for t in 1..=45 {
        let signals = [0, 0, u32::from(t >= 15)];
        let r = m.sample(t * S, signals).unwrap();
        if t == 10 {
            old = r.local[2]
        }
        if t >= 15 {
            assert!(!m.failed(old.unwrap()))
        }
        for job in r.local.into_iter().flatten() {
            assert!(m.failed(job))
        }
        assert_eq!(
            r.decision,
            if t == 45 {
                Decision::RestartCandidate
            } else {
                Decision::Continue
            }
        );
    }
    assert_eq!(
        m.sample(46 * S, [0, 0, 1]).unwrap().decision,
        Decision::Diagnostics
    );
}
#[test]
fn no_inference_from_a_missing_observer_or_unconfirmed_attempt() {
    let mut m = Monitor::new(1, 0, [0; 3], Prior::Clear);
    assert!(m.sample(S - 1, [0; 3]).is_none());
    for t in 1..=30 {
        let report = m.sample(t * S, [0; 3]).unwrap();
        if t == 10 {
            for job in report.local[..2].iter().flatten() {
                assert!(m.failed(*job))
            }
        }
        assert_eq!(report.decision, Decision::Continue);
    }
    assert!(m.sample(29 * S, [1; 3]).is_none());
    let r = m.sample(65 * S, [0; 3]).unwrap();
    assert!(r.gap);
    assert_eq!(r.local, [None; 3]);
    assert_eq!(r.decision, Decision::Continue);
}
#[test]
fn restart_history_includes_boot_elapsed_and_never_reuses_an_old_ticket() {
    for (prior, decision) in [
        (Prior::Unknown, Decision::Diagnostics),
        (Prior::Ago(570 * S), Decision::Diagnostics),
        (Prior::Ago(570 * S + 1), Decision::RestartCandidate),
    ] {
        let mut m = Monitor::new(2, 0, [u32::MAX; 3], prior);
        let mut other = Monitor::new(1, 0, [u32::MAX; 3], prior);
        for t in 1..=30 {
            let r = m.sample(t * S, [u32::MAX; 3]).unwrap();
            let stale = other.sample(t * S, [u32::MAX; 3]).unwrap();
            for job in stale.local.into_iter().flatten() {
                assert!(!m.failed(job))
            }
            for job in r.local.into_iter().flatten() {
                assert!(m.failed(job))
            }
            assert_eq!(
                r.decision,
                if t == 30 {
                    decision
                } else {
                    Decision::Continue
                }
            );
        }
    }
}

#[test]
fn pulses_are_independent_and_recovery_cannot_outlive_progress() {
    use atomfast_gateway::supervisor::Progress;
    let p = Progress::new();
    let mut m = Monitor::new(7, 101, p.snapshot(), Prior::Unknown);
    for n in 1..=10 {
        p.advance(Unit::Acquisition);
        p.advance(Unit::Control);
        assert_eq!(p.snapshot(), [n, 0, n]);
        let r = m.sample(101 + u64::from(n) * S, p.snapshot()).unwrap();
        if n == 10 {
            let ticket = r.local[1].unwrap();
            p.advance(Unit::Storage);
            let r = m.sample(101 + 11 * S, p.snapshot()).unwrap();
            assert_eq!(r.recovered, [None, Some((101, 101 + 11 * S)), None]);
            assert!(!m.failed(ticket));
        }
    }
}
#[test]
fn wrapped_counter_and_clock_jump_are_not_evidence_of_a_stall() {
    let mut m = Monitor::new(1, 0, [u32::MAX; 3], Prior::Clear);
    for n in 1..10 {
        m.sample(n * S, [u32::MAX; 3]).unwrap();
    }
    let r = m.sample(10 * S, [0; 3]).unwrap();
    assert_eq!(r.local, [None; 3]);
    let r = m.sample(40 * S, [0; 3]).unwrap();
    assert!(r.gap);
    assert_eq!(r.decision, Decision::Continue);
    assert_eq!(r.local, [None; 3]);
}

#[test]
fn busy_is_not_ready_and_only_current_request_can_be_taken_once() {
    use atomfast_gateway::supervisor::Progress;
    let p = Progress::new();
    for _ in 0..12 {
        assert!(!p.take_busy_request());
    }
    assert_eq!(p.snapshot(), [0; 3]);
    assert!(p.request_acquisition(0));
    assert_eq!(p.snapshot(), [0; 3]);
    assert!(p.take_busy_request());
    assert!(!p.take_busy_request());
    p.advance(Unit::Acquisition);
    assert!(!p.request_acquisition(0));
    assert!(p.request_acquisition(1));
    p.advance(Unit::Acquisition);
    assert!(!p.take_busy_request());
    assert!(p.request_acquisition(2));
    p.cancel_request();
    assert!(!p.take_busy_request());
    assert_eq!(p.snapshot(), [2, 0, 0]);
}

#[test]
fn only_a_rejected_attempt_can_fail_the_current_ticket() {
    use atomfast_gateway::supervisor::{Dispatch::*, Progress};
    for outcome in [Skipped, Submitted, Rejected] {
        let p = Progress::new();
        let mut m = Monitor::new(42, 0, p.snapshot(), Prior::Clear);
        for t in 1..=10 {
            p.advance(Unit::Storage);
            p.advance(Unit::Control);
            let r = m.observe(t * S, &p).unwrap();
            assert_eq!(r.local[0].is_some(), t == 10);
        }
        assert!(p.take_busy_request());
        assert!(p.finish_busy(outcome));
        assert!(!p.finish_busy(Rejected));
        assert!(!p.request_acquisition(0));
        for t in 11..=31 {
            p.advance(Unit::Storage);
            p.advance(Unit::Control);
            let r = m.observe(t * S, &p).unwrap();
            assert_eq!(r.decision, Decision::Continue);
            assert_eq!(r.recovered[0], None);
            assert_eq!(
                m.phase(Unit::Acquisition),
                if outcome == Rejected {
                    Phase::Failed
                } else {
                    Phase::Recovering
                }
            );
        }
        p.advance(Unit::Acquisition);
        assert_eq!(
            m.observe(32 * S, &p).unwrap().recovered[0],
            Some((0, 32 * S))
        );
        assert_eq!(m.phase(Unit::Acquisition), Phase::Ready);
    }
}
#[test]
fn gap_cancels_in_flight_result_even_without_new_progress() {
    use atomfast_gateway::supervisor::{Dispatch, Progress};
    let p = Progress::new();
    let mut m = Monitor::new(42, 0, p.snapshot(), Prior::Clear);
    for t in 1..=10 {
        m.observe(t * S, &p).unwrap();
    }
    assert!(p.take_busy_request());
    assert!(m.observe(12 * S, &p).unwrap().gap);
    for t in 13..=22 {
        m.observe(t * S, &p).unwrap();
    }
    assert!(!p.finish_busy(Dispatch::Rejected));
    assert!(p.take_busy_request());
    p.advance(Unit::Acquisition);
    assert!(!p.finish_busy(Dispatch::Rejected));
    assert_eq!(
        m.observe(23 * S, &p).unwrap().recovered[0],
        Some((12 * S, 23 * S))
    );
}

#[test]
fn global_stall_record_requires_overlap_and_real_progress_for_every_owner() {
    use atomfast_gateway::supervisor::Outage;
    let mut m = Monitor::new(8, 0, [0; 3], Prior::Unknown);
    for t in 1..=35 {
        let r = m
            .sample(t * S, [0, u32::from(t >= 2), u32::from(t >= 4)])
            .unwrap();
        for job in r.local.into_iter().flatten() {
            if job.unit == Unit::Acquisition {
                assert!(m.failed(job));
            }
        }
        assert_eq!(r.decision, Decision::Continue);
        assert_eq!(
            r.outage,
            if t == 34 {
                Some(Outage::Detected {
                    last: [0, 2 * S, 4 * S],
                    failed: [true, false, false],
                })
            } else {
                None
            }
        );
    }
    assert_eq!(m.sample(36 * S, [1, 1, 1]).unwrap().outage, None);
    assert_eq!(m.sample(37 * S, [1, 2, 2]).unwrap().outage, None);
    assert_eq!(
        m.sample(38 * S, [2, 3, 3]).unwrap().outage,
        Some(Outage::Resumed { since: 4 * S })
    );
    assert_eq!(m.sample(39 * S, [3, 4, 4]).unwrap().outage, None);
}
#[test]
fn gap_drops_common_interval_and_a_second_stall_is_reported_once() {
    use atomfast_gateway::supervisor::Outage;
    let mut m = Monitor::new(7, 0, [0; 3], Prior::Unknown);
    for t in (1..=30).chain(33..=64) {
        let r = m.sample(t * S, [u32::from(t >= 33); 3]).unwrap();
        assert_eq!(r.gap, t == 33);
        assert_eq!(
            r.outage,
            match t {
                30 => Some(Outage::Detected {
                    last: [0; 3],
                    failed: [false; 3]
                }),
                33 => Some(Outage::Interrupted { since: 0 }),
                63 => Some(Outage::Detected {
                    last: [33 * S; 3],
                    failed: [false; 3]
                }),
                _ => None,
            }
        );
        assert_eq!(r.decision, Decision::Continue);
    }
}

#[test]
fn board_guards_onset_not_detection_and_never_rearms_after_diagnosis() {
    use atomfast_gateway::supervisor::Inhibit;
    for (since, expected) in [
        (600 * S, Decision::Diagnostics),
        (600 * S + 1, Decision::Diagnostics),
        (601 * S, Decision::Diagnostics),
        (601 * S + 1, Decision::RestartCandidate),
    ] {
        let mut m = Monitor::new(9, since - S, [0; 3], Prior::BootClock);
        m.sample(since, [1; 3]).unwrap();
        for t in 1..=30 {
            let r = m.sample(since + t * S, [1; 3]).unwrap();
            for job in r.local.into_iter().flatten() {
                assert!(m.failed(job));
            }
            if t == 30 {
                assert_eq!(r.decision, expected);
                assert_eq!(r.inhibit, (since <= 601 * S).then_some(Inhibit::BootWindow));
            }
        }
        for t in 31..=680 {
            let r = m.sample(since + t * S, [2; 3]).unwrap();
            for job in r.local.into_iter().flatten() {
                assert!(m.failed(job));
            }
            assert_eq!(r.decision, Decision::Diagnostics);
        }
    }
}
#[test]
fn board_repeated_common_failure_is_latched_even_without_confirmed_driver_results() {
    use atomfast_gateway::supervisor::Inhibit;
    for (distance, lock) in [(600, true), (601, true), (602, false)] {
        let mut m = Monitor::new(9, 700 * S, [0; 3], Prior::BootClock);
        for t in 1..=distance + 31 {
            let counter = t.min(distance + 1) as u32;
            let counters = if (1..=31).contains(&t) {
                [1; 3]
            } else {
                [counter; 3]
            };
            let r = m.sample((700 + t) * S, counters).unwrap();
            if t == distance + 31 {
                assert_eq!(r.inhibit, lock.then_some(Inhibit::Repeated));
                assert_eq!(
                    r.decision,
                    if lock {
                        Decision::Diagnostics
                    } else {
                        Decision::Continue
                    }
                );
            } else {
                assert_eq!(r.decision, Decision::Continue);
            }
        }
    }
}
#[test]
fn missed_samples_do_not_establish_that_owners_were_healthy_after_boot() {
    use atomfast_gateway::supervisor::Inhibit;
    let mut m = Monitor::new(10, 0, [0; 3], Prior::BootClock);
    assert!(m.sample(800 * S, [3; 3]).unwrap().gap);
    for t in 801..=830 {
        let r = m.sample(t * S, [3; 3]).unwrap();
        for job in r.local.into_iter().flatten() {
            assert!(m.failed(job));
        }
        if t == 830 {
            assert_eq!(r.inhibit, Some(Inhibit::Unverified));
            assert_eq!(r.decision, Decision::Diagnostics);
        }
    }
}
