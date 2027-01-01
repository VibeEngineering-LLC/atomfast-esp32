#[path = "support/flash.rs"]
mod flash;
use atomfast_gateway::{
    afm_store::{
        events::Event,
        status::{self, Binding},
        Store, DESCRIPTOR,
    },
    catalog,
    cold::Journal,
    media::{Media, PAGE},
    placement::{PageSummary, PAGES},
    registration::{self, Boot},
};
use flash::{Chip, FMT, ID};
const B: Binding = Binding {
    target: [0; 24],
    database_generation: 0,
    revision: 1,
    medium: [0; 16],
};
fn seed() -> Chip {
    let mut chip = Chip::default();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    assert!(status::initialize(&mut d, B));
    assert!(registration::initialize(&mut d, ID));
    assert!(catalog::initialize(&mut d));
    let mut store = Store::provision(&mut media, FMT, ID, &d, &mut p).unwrap();
    Boot::begin(&mut store, 1, &mut d, &mut p).unwrap();
    chip
}
fn event(n: u64) -> Event<'static> {
    Event {
        next_seq: n,
        dictionary_revision: 1,
        mono_us: n * 100,
        config_revision: 1,
        payload: &[7; 128],
    }
}
#[test]
fn fill_wrap_and_cut() {
    let mut chip = seed();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    let mut map = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    for n in 1..=2562 {
        let r = store
            .append_event(
                store.generation(),
                event(n),
                &mut d,
                &mut map,
                &mut p,
                |_, _| true,
            )
            .unwrap();
        assert_eq!(&r[8..16], &n.to_le_bytes());
    }
    // The dictionary adds one erase/program before the emergency page.
    // Interrupt both partial and complete writes at every boundary.
    for (cut, limit) in
        core::iter::once((0, 0)).chain((1..=12).flat_map(|cut| [96, PAGE].map(|n| (cut, n))))
    {
        let mut c = chip.clone();
        c.cut = c.n + cut;
        c.limit = limit;
        let mut media = Media::new(&mut c).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let result = store.append_event(
            store.generation(),
            event(2563),
            &mut d,
            &mut map,
            &mut p,
            |_, _| true,
        );
        assert_eq!(result.is_ok(), cut == 0);
        let mut media = Media::new(&mut c).unwrap();
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let published = cut == 0 || (cut == 12 && limit == PAGE);
        let t = store.losses(&mut d, &mut p).unwrap();
        assert_eq!(
            (t.events, t.events_without_detail, t.lost),
            (u64::from(published), 0, 0)
        );
        assert_eq!(store.event(1, &mut d, &mut map, &mut p).is_err(), published);
        assert_eq!(
            store.event(2563, &mut d, &mut map, &mut p).is_ok(),
            published
        );
        if published {
            let first = store.loss(0, &mut d, &mut p).unwrap();
            assert!(first.event());
            assert_eq!((first.first, first.boot, first.start_us), (1, 1, 100));
        }
        let mut pages = vec![PageSummary::default(); PAGES];
        let opened = Journal::open(
            &mut media,
            FMT,
            ID,
            B,
            &mut pages,
            &mut d,
            &mut map,
            &mut p,
            |_| true,
            |_| true,
        );
        if cut >= 11 && !published {
            assert!(opened.is_err());
            continue;
        }
        let mut journal = opened.unwrap();
        assert_eq!(
            journal
                .append_event(event(2563), &mut d, &mut map, &mut p, |_, _| true)
                .is_ok(),
            !published
        );
        if cut == 0 {
            let access = atomfast_gateway::http::Access {
                authorized: true,
                command: atomfast_gateway::discovery::Context {
                    csrf_verified: false,
                    measuring: false,
                    records: 0,
                },
            };
            let mut out = [0; 4096];
            for (end, lo, hi) in [("0", 2563, 2563), ("2562", 2542, 2562), ("21", 2, 21)] {
                let reply = journal.gap_report(end, access, &mut d, &mut map, &mut p, &mut out);
                assert_eq!(reply.status, 200);
                let data: serde_json::Value = serde_json::from_slice(reply.json).unwrap();
                assert_eq!(data["first"], "2");
                let rows = data["rows"].as_array().unwrap();
                assert_eq!(rows.len(), hi - lo + 1);
                for (n, r) in (lo..=hi).zip(rows) {
                    assert_eq!(r["seq"], n.to_string());
                    assert_eq!(r["kind"], 0);
                }
            }
            assert_eq!(
                journal
                    .gap_report("1", access, &mut d, &mut map, &mut p, &mut out)
                    .status,
                409
            );
        }
        let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let t = store.losses(&mut d, &mut p).unwrap();
        assert_eq!(t.events, 1);
    }
}
#[test]
fn rejected_input_or_damaged_event_does_not_issue_a_boot() {
    let mut chip = seed();
    let mut media = Media::new(&mut chip).unwrap();
    let mut d = [0; DESCRIPTOR];
    let mut p = [0; PAGE];
    let mut map = [0; PAGE];
    let mut store = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let g = store.generation();
    assert!(store
        .append_event(g, event(1), &mut d, &mut map, &mut p, |_, _| false)
        .is_err());
    store
        .append_event(g, event(1), &mut d, &mut map, &mut p, |_, _| true)
        .unwrap();
    let gen = store.generation();
    let mut bad = event(2);
    bad.dictionary_revision = 2;
    assert!(store
        .append_event(gen, bad, &mut d, &mut map, &mut p, |_, _| true)
        .is_err());
    let writes = chip.n;
    chip.pages
        .values_mut()
        .find(|p| &p[..4] == b"AFE1")
        .unwrap()[144] ^= 1;
    let mut media = Media::new(&mut chip).unwrap();
    let mut pages = vec![PageSummary::default(); PAGES];
    assert!(Journal::open(
        &mut media,
        FMT,
        ID,
        B,
        &mut pages,
        &mut d,
        &mut map,
        &mut p,
        |_| true,
        |_| true
    )
    .is_err());
    assert_eq!(chip.n, writes);
}
