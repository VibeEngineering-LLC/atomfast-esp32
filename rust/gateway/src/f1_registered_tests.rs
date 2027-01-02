use super::*;
use crate::{config::Selection, media::Media, registration::Boot};
mod flash {
    use crate as atomfast_gateway;
    include!("../tests/support/flash.rs");
}
const V: Volume = Volume {
    instance: flash::ID,
    board: *b"BOARD1",
    accounting_area: Some([7; 24]),
    binding: status::Binding {
        medium: [3; 16],
        revision: 1,
        target: [0; 24],
        database_generation: 0,
    },
};
fn seed(raw: bool, register_again: bool) -> flash::Chip {
    seed_cfg(raw as usize, register_again, None, *b"abcdefgh")
}
fn seed_cfg(
    count: usize,
    register_again: bool,
    peer: Option<crate::gatt::Peer>,
    pass: [u8; 8],
) -> flash::Chip {
    seed_sources(count, register_again, peer, pass, false)
}
fn seed_sources(
    count: usize,
    register_again: bool,
    peer: Option<crate::gatt::Peer>,
    pass: [u8; 8],
    two: bool,
) -> flash::Chip {
    seed_with_clock(count, register_again, peer, pass, two, false)
}
fn seed_with_clock(
    count: usize,
    register_again: bool,
    peer: Option<crate::gatt::Peer>,
    pass: [u8; 8],
    two: bool,
    dated: bool,
) -> flash::Chip {
    use crate::afm_store::{
        status::{Patch, State, Status},
        Edit,
    };
    use atomfast_core::{
        afm::Change,
        decoder::{Sample, Session},
        ledger::Reading,
        raw::{RawSlot, Timestamp},
    };
    let mut chip = flash::Chip::default();
    let mut m = Media::new(&mut chip).unwrap();
    let mut d = [0; 4032];
    let mut p = [0; 4096];
    V.prepare(&mut m, &mut d, &mut p).unwrap();
    let mut cfg = crate::wifi_record::initial();
    assert!(crate::selection_record::encode(
        &mut cfg,
        Selection {
            device: peer.map(|p| p.device()),
            revision: u64::from(peer.is_some())
        },
        peer
    ));
    cfg[37] = 2;
    cfg[38] = 4;
    cfg[39] = 8;
    cfg[40..44].copy_from_slice(b"TEST");
    cfg[72..80].copy_from_slice(&pass);
    crate::settings::commit(&mut m, 0, &cfg, &mut p).unwrap();
    crate::settings::commit(&mut m, 1, &cfg, &mut p).unwrap();
    let mut st = Store::mount(&mut m, flash::FMT, V.instance, &mut p, |_| true).unwrap();
    let boot = Boot::begin(&mut st, 1, &mut d, &mut p).unwrap();
    for pos in 0..count {
        let generation = st.generation();
        st.prepare_status(
            generation,
            V.binding,
            &[Patch {
                slot: pos,
                expected: Status::EMPTY,
                next: Status {
                    state: State::Ready,
                    internal: true,
                    card: false,
                    correction: false,
                },
            }],
            &mut d,
            &mut p,
        )
        .unwrap();
        let source_id = if two && pos == 1 { 2 } else { 1 };
        let device = 4 + source_id;
        let revision = if source_id == 1 { 1 } else { 3 };
        let index = st
            .add_source(
                catalog::Source {
                    device,
                    source_id,
                    config_revision: source_id,
                    dictionary_revision: revision,
                    source_revision: 1,
                },
                &mut d,
                &mut p,
            )
            .unwrap();
        let session = Session {
            device,
            selection: source_id,
            connection: 7 + if two { pos as u64 } else { 0 },
        };
        let fields = registration::Raw {
            dictionary_revision: revision,
            source_revision: 1,
            source_id,
            config_revision: source_id,
            timestamp: match (dated, pos) {
                (true, 1) => Timestamp::Browser(1700000000123456),
                (true, 2) => Timestamp::Ntp(1700000002123456),
                _ => Timestamp::Unknown,
            },
            interval_us: 0,
            sample_flags: 0,
            valid: true,
        };
        let stream = if source_id == 2 { 0x80000002 } else { 1 };
        let meta = boot
            .raw_for(&mut d, session, fields, index, stream)
            .unwrap();
        let reading = Reading {
            session,
            at_us: 1000 + pos as u64 * 2_000_000,
            value: Sample {
                raw: [0, 0, 0, 128, 63, 0, 0, 0, 63, 8, 0, 80, 254],
                flags: 0,
                dose_msv: 1.0,
                rate_usvh: 0.5,
                pulses_2s: 8,
                cps: 4.0,
                battery_pct: Some(80),
                temp_c: -2,
            },
        };
        let slot = RawSlot::from_reading(meta, &reading)
            .encode(&reading)
            .unwrap();
        st.commit(
            generation,
            &[Edit {
                page: (pos / 21) as u16,
                index: pos % 21,
                change: Change::Insert,
                slot: &slot,
            }],
            &d,
            |_| true,
            &mut p,
        )
        .unwrap();
        st.restore(&mut p).unwrap();
        if register_again && pos + 1 == count {
            let g = st.generation();
            Boot::begin(&mut st, g, &mut d, &mut p).unwrap();
        }
    }
    chip
}
fn scan(chip: &mut flash::Chip) -> Option<Plan> {
    let before = chip.n;
    let mut m = Media::new(&mut *chip).unwrap();
    let result = project(&mut m, V, &mut [[0; 4096]; 2], &mut [0; 4032]);
    assert_eq!(chip.n, before);
    result
}
#[test]
fn registered_wifi_is_private_and_ap_needs_empty_bound_volume() {
    let peer = Some(crate::gatt::Peer {
        address: [1, 2, 3, 4, 5, 6],
        address_type: 0,
    });
    let mut chip = seed_cfg(0, true, peer, *b"12345678");
    let a = scan(&mut chip).unwrap();
    assert!(a.ap_eligible());
    let mut other = seed_cfg(0, true, peer, *b"ABCDEFGH");
    assert_eq!(scan(&mut other).unwrap().projection, a.projection);
    let mut raw = seed_cfg(1, true, peer, *b"ABCDEFGH");
    assert!(!scan(&mut raw).unwrap().ap_eligible());
    let mut n = 0;
    let mut m = Media::new(&mut chip).unwrap();
    pass(&mut m, V, &mut [[0; 4096]; 2], &mut [0; 4032], |b| {
        if n >= 128 && n < 128 + 16 * 4160 && b.len() == 4096 {
            assert_eq!(*b, [0; 4096])
        }
        n += b.len();
        true
    })
    .unwrap();
    assert_eq!(n, 23_337_728);
}
#[test]
fn registered_multiple_pages_match_actual_journal() {
    for n in [2, 22, 65] {
        let mut chip = seed_cfg(n, true, None, *b"abcdefgh");
        let plan = scan(&mut chip).expect("multiple rows");
        assert_eq!(plan.limit, n as u64);
        let mut m = Media::new(&mut chip).unwrap();
        let mut pages = std::vec![crate::placement::PageSummary::default();crate::placement::PAGES];
        let mut p = [0; 4096];
        let mut d = [0; 4032];
        {
            let journal = crate::cold::Journal::open(
                &mut m,
                FORMAT,
                V.instance,
                V.binding,
                &mut pages,
                &mut d,
                &mut [0; 4096],
                &mut p,
                |d| allowed(V, d),
                |s| raw::decode(s).is_ok(),
            )
            .unwrap();
            assert_eq!(journal.boot(), plan.boot + 1);
            assert_eq!(journal.generation(), plan.generation + 1);
        }
        let mut st = Store::mount(&mut m, FORMAT, V.instance, &mut p, |d| allowed(V, d)).unwrap();
        st.active_descriptor(&mut p).unwrap();
        assert_eq!(digest(&p).unwrap(), plan.expected);
    }
}
#[test]
fn registered_separate_sources_and_two_passes() {
    let mut chip = seed_sources(3, true, None, *b"abcdefgh", true);
    let mut m = Media::new(&mut chip).unwrap();
    let mut sizes = [0usize; 2];
    let mut pages = [[0; 4096]; 2];
    let mut d = [0; 4032];
    let plan = inspect(&mut m, V, &mut pages, &mut d, |i, b| {
        sizes[i as usize - 1] += b.len();
        true
    })
    .unwrap();
    assert_eq!(sizes, [23_337_728; 2]);
    assert_eq!(plan.limit, 3);
    assert_eq!(registration::last(&d, V.instance, 1), Some(2));
    assert_eq!(registration::last(&d, V.instance, 0x80000002), Some(1));
    assert!(inspect(&mut m, V, &mut pages, &mut d, |i, _| i != 2).is_none());
    for id in [7741, 7773] {
        let mut broken = chip.clone();
        broken.pages.get_mut(&(id * 4096)).unwrap()[150] ^= 1;
        assert!(scan(&mut broken).is_none())
    }
}
#[test]
fn registered_root_and_settings() {
    for raw in [false, true] {
        let mut chip = seed(raw, true);
        let plan = scan(&mut chip).unwrap();
        assert!(!plan.ap_eligible());
        if raw {
            assert_eq!(
                plan.projection,
                [
                    0x37, 0x4f, 0x01, 0x34, 0x75, 0xe1, 0x37, 0xaa, 0x76, 0xc5, 0x63, 0xa1, 0x9c,
                    0x44, 0x74, 0xc9, 0x19, 0xc5, 0x23, 0xe7, 0x62, 0x1f, 0x2f, 0xe2, 0x50, 0xda,
                    0x90, 0x55, 0xf8, 0xe4, 0x25, 0xf2
                ]
            );
        }
        let g = plan.generation + 1;
        let b = plan.boot + 1;
        for code in [1, 2, 3] {
            let step = plan
                .transition(code, b, g, plan.limit, plan.expected)
                .unwrap();
            assert_eq!(step.old, g - u64::from(code == 1));
            assert_eq!(step.new, g);
            assert!(plan
                .transition(code, b, g, plan.limit + 1, plan.expected)
                .is_none());
            assert!(plan.transition(code, b, g, plan.limit, [0; 32]).is_none());
            assert!(plan
                .transition(code, b, g - 1, plan.limit, plan.expected)
                .is_none());
            assert!(plan
                .transition(code, b - 1, g, plan.limit, plan.expected)
                .is_none());
        }
        assert_eq!(plan.limit, u64::from(raw));
        let mut m = Media::new(&mut chip).unwrap();
        let mut p = [0; 4096];
        let mut st = Store::mount(&mut m, flash::FMT, V.instance, &mut p, |_| true).unwrap();
        Boot::begin(&mut st, plan.generation, &mut [0; 4032], &mut p).unwrap();
        st.active_descriptor(&mut p).unwrap();
        assert_eq!(digest(&p).unwrap(), plan.expected);
    }
}
#[test]
fn registered_rejects_unmapped_corruption_and_boot_gap() {
    assert!(scan(&mut seed(true, false)).is_none());
    let base = seed(true, true);
    for id in [19, 26, 33, 34, 38, 3008, 7675, 7676, 7743, 7775] {
        let mut altered = base.clone();
        altered.pages.get_mut(&(id * 4096)).unwrap()[150] ^= 1;
        assert!(scan(&mut altered).is_none(), "page {id}");
    }
    let mut altered = base.clone();
    altered.pages.insert(3007 * 4096, [0; 4096]);
    assert!(scan(&mut altered).is_none());
}
#[test]
fn f1h1_two_sources_65_to_full_browser_csv() {
    use crate::cold::history_cut::POOL;
    use std::{
        format,
        io::Write,
        process::{Command, Stdio},
        vec,
    };
    let mut chip = seed_with_clock(65, true, None, *b"abcdefgh", true, true);
    let mut media = Media::new(&mut chip).unwrap();
    let mut pages = vec![crate::placement::PageSummary::default(); crate::placement::PAGES];
    let mut pool = vec![0u8; POOL];
    let mut p = [0; 4096];
    let mut map = [0; 4096];
    let mut d = [0; 4032];
    let mut j = crate::cold::Journal::open(
        &mut media,
        FORMAT,
        V.instance,
        V.binding,
        &mut pages,
        &mut d,
        &mut map,
        &mut p,
        |d| allowed(V, d),
        |s| raw::decode(s).is_ok(),
    )
    .unwrap();
    assert!(j.attach_pool(pool.as_mut_slice().try_into().unwrap(), V.board));
    let mut out = vec![0; 65536];
    let mut rows = 0;
    // Optional cross-runtime check. Pipes only, no listener or fixture files.
    let mut client = std::env::var_os("AF_F1H1_NODE").map(|_| {
        Command::new("node")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/f1/history-wire.mjs"),
            )
            .stdin(Stdio::piped())
            .spawn()
            .unwrap()
    });
    for i in 0..900 {
        let path = format!("/api/v1/history/full?cut={}&part={i}", u8::from(i != 0));
        let n = j
            .history_full(
                &path,
                [1; 32],
                i * 200_000,
                &mut d,
                &mut map,
                &mut p,
                &mut out,
            )
            .unwrap();
        assert_eq!(&out[..4], b"F1H1");
        if i == 0 {
            assert_eq!(n, 4272)
        }
        if i == 1 {
            for (pos, quality, utc) in [(1, 3, 1700000000123456i64), (2, 2, 1700000002123456)] {
                let base = 128 + 224 * pos + 32;
                assert_eq!(out[base + 92], quality);
                assert_eq!(&out[base + 72..base + 80], &utc.to_le_bytes());
            }
            rows = out[128..n].chunks_exact(224).filter(|r| r[1] == 1).count()
        }
        if let Some(child) = &mut client {
            let w = child.stdin.as_mut().unwrap();
            w.write_all(&(n as u32).to_le_bytes()).unwrap();
            w.write_all(&out[..n]).unwrap();
        }
        if out[4] == 1 {
            assert_eq!(i, 743);
            break;
        }
    }
    assert_eq!(rows, 65);
    assert_eq!(out[4], 1);
    if let Some(mut child) = client {
        assert!(child.wait().unwrap().success())
    }
}

#[test]
fn portal_ring_full_skip_resume_reboot(){
    use crate::{radio_task::{Task,Driver,Signal},ble::Receiver,gatt::{Client,Peer},cold::RingGate};
    use atomfast_core::{decoder::{Sample,Session},ledger::Reading};
    struct Mock;
    impl Driver for Mock {
        type Error=();
        fn start(&mut self,_:&Receiver,_:Session,_:Peer,_:Client)->Result<(),()>{unreachable!()}
        fn close(&mut self,_:Session)->Result<bool,()>{unreachable!()}
        fn poll(&mut self,_:&mut Receiver)->Result<Signal,()>{unreachable!()}
    }
    const CAP:usize=status::SLOTS;
    let mut chip=seed_cfg(CAP-1,false,None,*b"abcdefgh");
    let mut media=Media::new(&mut chip).unwrap();
    let mut pages=std::vec![crate::placement::PageSummary::default();crate::placement::PAGES];
    let (mut d,mut map,mut p)=([0;4032],[0;4096],[0;4096]);
    for pass in 0..=2 {
        let mut j=crate::cold::Journal::open(&mut media,FORMAT,V.instance,V.binding,&mut pages,&mut d,&mut map,&mut p,
            |d|V.effective(d).is_some(),|s|atomfast_core::raw::decode(s).is_ok()).unwrap();
        j.bench_history(&mut p,true).unwrap();
        let mut t=Task::restore(Mock,Selection{device:None,revision:0},None).unwrap();
        let sample=Reading{session:Session{device:5,selection:1,connection:8},at_us:1_000_000,
            value:Sample{raw:[0,0,0,128,63,0,0,0,63,8,0,80,254],flags:0,dose_msv:1.0,rate_usvh:0.5,
            pulses_2s:8,cps:4.0,battery_pct:Some(80),temp_c:-2}};
        if pass==0 {
            let gate=j.ring_gate(&mut p).unwrap();
            assert!(matches!(gate,RingGate::Free));
            t.ring_inject(sample,1);
            crate::runtime::ring_test_write(&mut t,&mut j,&gate,&mut d,&mut p,&mut map).unwrap();
            j.bench_commit(&mut p,1,sample.value.raw).unwrap();
        }
        let mut stale=crate::cold::history::check_ring_pages(&mut j,&mut p,CAP as u64+pass);
        let before=j.generation();
        let gate=j.ring_gate(&mut p).unwrap();
        assert!(matches!(gate,RingGate::Blocked));
        t.ring_inject(sample,2);
        assert!(matches!(crate::runtime::ring_test_write(&mut t,&mut j,&gate,&mut d,&mut p,&mut map),
            Err(crate::runtime::CycleError::Route)));
        assert!(t.skip_unarchived(2));
        assert!(!t.skip_unarchived(2));
        for ticket in 3..=130 {
            assert!(matches!(j.ring_gate(&mut p).unwrap(),RingGate::Blocked));
            t.ring_inject(sample,ticket);
            assert!(t.skip_unarchived(ticket));
            assert!(t.pending().is_none());
        }
        assert_eq!(j.generation(),before);
        let place=j.reserve_raw([CAP as u32,0,0],&mut d,&mut map,&mut p).unwrap();
        let old=place.displaced().unwrap();
        assert_eq!(atomfast_core::raw::decode(old).unwrap().meta.seq,1+pass);
        crate::ring_ack::confirm_for_test(old);
        let gate=j.ring_gate(&mut p).unwrap();
        assert!(gate.matches(&place));
        assert!(!crate::ring_ack::permit(old));
        let mut wrong=*old;
        wrong[191]^=1;
        assert!(!RingGate::Archived(wrong).matches(&place));
        let reading=Reading{at_us:4_000_000,..sample};
        t.ring_inject(reading,131);
        crate::runtime::ring_test_write(&mut t,&mut j,&gate,&mut d,&mut p,&mut map).unwrap();
        j.bench_commit(&mut p,131,sample.value.raw).unwrap();
        assert_eq!(j.loss_totals(&mut d,&mut p).unwrap().lost,pass+1);
        crate::cold::history::check_ring_stale(&mut j,&mut stale,&mut p);
    }
}

#[cfg(not(target_os = "espidf"))]
mod first_start_recovery {
    use super::*;
    use crate::first_start::{inspect, State};
    extern crate std;

    const HOME: u32 = 0xbc0000;
    const ROOT: u32 = HOME + (4665 + 2) * 4096;

    fn interrupted(count: usize) -> flash::Chip {
        let mut chip = seed_cfg(count, false, None, *b"abcdefgh");
        // Recreate the exact boundary after copy-back and erase, before program.
        let restored = chip.pages.remove(&(ROOT + 4096)).unwrap();
        let active = &chip.pages[&ROOT];
        assert_eq!((active[5], restored[5]), (1, 0));
        assert_eq!(active[64..], restored[64..]);
        assert_eq!(&active[32..40], &(count as u64 * 2 + 1).to_le_bytes());
        chip
    }

    fn admit(chip: &mut flash::Chip) -> Option<State> {
        let writes = chip.n;
        let state = inspect(&mut Media::new(&mut *chip).unwrap(), V.board,
            &mut [[0; PAGE]; 2], &mut [0; PAGE - 64]);
        assert_eq!(writes, chip.n);
        state
    }

    fn open(chip: &mut flash::Chip, allowed: bool) -> Option<(u64, u64)> {
        let mut media = Media::new(chip).unwrap();
        let mut pages = std::vec![crate::placement::PageSummary::default(); 4665];
        let mut d = [0; PAGE - 64];
        let mut p = [0; PAGE];
        let mut journal = crate::cold::Journal::open(&mut media, FORMAT, V.instance,
            V.binding, &mut pages, &mut d, &mut [0; PAGE], &mut p,
            |root| V.effective(root).is_some(), |_| allowed).ok()?;
        let boot = journal.registered_page(&mut d, &mut p)?;
        Some((boot, registration::last(&d, V.instance, 1)?))
    }

    #[test]
    fn copied_tail_at_generation_561_survives_two_boots() {
        let mut chip = interrupted(280);
        assert_eq!(&chip.pages[&ROOT][6..8], &14u16.to_le_bytes());
        assert_eq!(&chip.pages[&ROOT][40..42], &13u16.to_le_bytes());
        let before = chip.pages.clone();
        assert!(admit(&mut chip) == Some(State::Installed(V, 561, 1)));
        assert_eq!(open(&mut chip, true), Some((2, 280)));
        assert_eq!(open(&mut chip, true), Some((3, 280)));
        for page in 0..14 {
            let key = HOME + page * 4096;
            assert_eq!(chip.pages[&key], before[&key]);
        }
    }

    #[test]
    fn ambiguous_tail_or_failed_catalog_never_writes() {
        let seed = interrupted(1);
        for case in 0..7 {
            let mut chip = seed.clone();
            match case {
                0 => chip.pages.get_mut(&HOME).unwrap()[90] ^= 1,
                1 => chip.pages.get_mut(&(38 * 4096)).unwrap()[90] ^= 1,
                2 => chip.pages.entry(ROOT + 4096).or_insert([255; PAGE])[4095] = 0,
                3 => chip.pages.get_mut(&ROOT).unwrap()[60] ^= 1,
                4 | 5 => {
                    let root = chip.pages.get_mut(&ROOT).unwrap();
                    if case == 4 {
                        root[56] = 1; // unresolved, despite correct CRC
                    } else {
                        root[32..40].copy_from_slice(&5u64.to_le_bytes());
                    }
                    let crc = page_crc(root);
                    root[60..64].copy_from_slice(&crc.to_le_bytes());
                }
                _ => {} // admission succeeds but the caller rejects the body
            }
            let before = chip.pages.clone();
            let writes = chip.n;
            assert_eq!(admit(&mut chip).is_some(), case == 6, "case {case}");
            assert_eq!(open(&mut chip, case != 6), None, "case {case}");
            assert_eq!(chip.n, writes);
            assert!(chip.pages == before);
        }
    }

    #[test]
    fn second_cut_during_republication_leaves_both_data_copies_intact() {
        let seed = interrupted(1);
        for (step, limit) in [(1, 0), (1, PAGE), (2, 0), (2, 64), (2, PAGE)] {
            let mut chip = seed.clone();
            chip.cut = chip.n + step;
            chip.limit = limit;
            assert_eq!(open(&mut chip, true), None);
            assert_eq!(chip.n, chip.cut);
            for key in [ROOT, HOME, 38 * 4096] {
                assert_eq!(chip.pages[&key], seed.pages[&key]);
            }
            let writes = chip.n;
            if step == 2 && limit == 64 {
                // A torn successor is not evidence of a blank bank.
                assert!(admit(&mut chip).is_none());
                assert_eq!(open(&mut chip, true), None);
                assert_eq!(chip.n, writes);
            } else {
                let g = if step == 2 && limit == PAGE { 4 } else { 3 };
                assert!(admit(&mut chip) == Some(State::Installed(V, g, 1)));
                assert_eq!(open(&mut chip, true), Some((2, 1)));
            }
        }
    }
}
