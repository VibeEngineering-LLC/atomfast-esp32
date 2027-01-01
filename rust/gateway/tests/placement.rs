//! ХР-06, AFM1 without a card. Page and slot order deliberately differ from
//! registration order. Replace complete page summaries after each write.

use atomfast_core::retention::Stream::{self, Aggregate, Environment, Raw};
use atomfast_gateway::afm_store::status::State;
use atomfast_gateway::placement::{Entry, Index, PageSummary, Reason};

fn row(stream: Stream, order: u64, confirmed: bool) -> Option<Entry> {
    Some(Entry {
        stream,
        order,
        state: if confirmed {
            State::Witnessed
        } else {
            State::Ready
        },
    })
}

fn page(stream: Stream, start: u64) -> [Option<Entry>; 21] {
    core::array::from_fn(|i| row(stream, start + i as u64, false))
}

#[test]
fn free_then_oldest_confirmed_across_streams_then_disabled() {
    let mut summaries = [PageSummary::default(), PageSummary::default()];
    let mut index = Index::new(&mut summaries).unwrap();
    let targets = [18, 24, 0];
    let mut a = page(Raw, 100);
    let mut b = page(Aggregate, 200);
    a[1] = row(Raw, 1, false);
    a[2] = row(Environment, 9, false);
    a[3] = row(Raw, 50, true);
    b[4] = row(Environment, 7, false);
    b[8] = row(Environment, 40, true);
    b[11] = row(Aggregate, 30, true);
    b[20] = None;
    index.replace(0, a).unwrap();
    index.replace(1, b).unwrap();

    for (n, (p, i, reason)) in [
        (1, 20, Reason::Free),
        (1, 11, Reason::Confirmed),
        (1, 8, Reason::Confirmed),
        (0, 3, Reason::Confirmed),
        (1, 4, Reason::Disabled),
        (0, 2, Reason::Disabled),
        (0, 1, Reason::Reclaim),
    ]
    .into_iter()
    .enumerate()
    {
        let choice = index.choose(Aggregate, targets).unwrap();
        assert_eq!((choice.page, choice.index, choice.reason), (p, i, reason));
        let rows = if p == 0 { &mut a } else { &mut b };
        rows[i] = row(Aggregate, 300 + n as u64, false);
        index.replace(p, *rows).unwrap();
    }
}

#[test]
fn reclaim_only_excess_then_replace_own_oldest() {
    let mut summaries = core::array::from_fn::<_, 3, _>(|_| PageSummary::default());
    let mut index = Index::new(&mut summaries).unwrap();
    let mut raw = page(Raw, 100);
    let mut agg = page(Aggregate, 200);
    let mut env = page(Environment, 300);
    agg[13] = row(Aggregate, 1, false);
    env[17] = row(Environment, 2, false);
    env[5] = row(Environment, 3, false);
    raw[19] = row(Raw, 4, false);
    index.replace(0, raw).unwrap();
    index.replace(1, agg).unwrap();
    index.replace(2, env).unwrap();
    let targets = [20, 23, 20];

    // 21/21/21. Both donors exceed their target by one.
    let first = index.choose(Aggregate, targets).unwrap();
    assert_eq!(
        (first.page, first.index, first.reason),
        (2, 17, Reason::Reclaim)
    );
    env[17] = row(Aggregate, 400, false);
    index.replace(2, env).unwrap();

    // 21/22/20. Order 3 is now protected, despite being older than order 4.
    let second = index.choose(Aggregate, targets).unwrap();
    assert_eq!(
        (second.page, second.index, second.reason),
        (0, 19, Reason::Reclaim)
    );
    raw[19] = row(Aggregate, 401, false);
    index.replace(0, raw).unwrap();

    // 20/23/20. Replacing the whole page would destroy unrelated streams.
    let own = index.choose(Aggregate, targets).unwrap();
    assert_eq!((own.page, own.index, own.reason), (1, 13, Reason::Own));
    let other = index.choose(Environment, targets).unwrap();
    assert_eq!((other.page, other.index, other.reason), (2, 5, Reason::Own));
}

#[test]
fn incomplete_index_disabled_input_and_invalid_totals_do_not_allocate() {
    let mut summaries = [PageSummary::default(), PageSummary::default()];
    let mut index = Index::new(&mut summaries).unwrap();
    assert!(index.choose(Raw, [42, 0, 0]).is_err());
    for _ in 0..2 {
        index.replace(1, [None; 21]).unwrap();
        assert!(index.choose(Raw, [42, 0, 0]).is_err());
    }
    index.replace(0, page(Raw, 1)).unwrap();
    assert!(index.choose(Aggregate, [42, 0, 0]).is_err());
    for invalid in [[41, 0, 0], [43, 0, 0], [u32::MAX, 43, 0]] {
        assert!(index.choose(Raw, invalid).is_err());
    }
    let choice = index.choose(Raw, [42, 0, 0]).unwrap();
    assert_eq!((choice.page, choice.reason), (1, Reason::Free));
}

#[test]
fn full_s1_never_selects_service_words_or_uses_sequence_instead_of_age() {
    use atomfast_gateway::placement::PAGES;
    let mut pages = vec![PageSummary::default(); PAGES];
    let mut index = Index::new(&mut pages).unwrap();
    for id in 0..PAGES {
        let mut rows = page(Raw, (id * 21 + 10) as u64);
        if id + 1 == PAGES {
            rows[20] = row(Environment, 1, true);
        }
        index.replace(id as u16, rows).unwrap();
    }
    let targets = [97_965, 0, 0];
    let last = index.choose(Raw, targets).unwrap();
    assert_eq!(
        (last.page, last.index, last.reason),
        (4664, 20, Reason::Confirmed)
    );
    index.replace(last.page, page(Raw, 100_000)).unwrap();
    let first = index.choose(Raw, targets).unwrap();
    assert_eq!((first.page, first.index, first.reason), (0, 0, Reason::Own));
    assert!(index.replace(4665, page(Raw, 0)).is_err());
    assert!(core::mem::size_of::<PageSummary>() * PAGES <= 224_000);
}
