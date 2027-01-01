//! F06a. Dedicated RAM volume only. No hardware Flash implementation is imported.
#![forbid(unsafe_code)]
#[cfg(feature = "f1-fixture")]
#[path = "f1fixture/model.rs"]
mod model;
#[cfg(feature = "f1-fixture")]
fn main() {
    // Case IDs only. The host accepts no page, key, outcome or victim index.
    #[cfg(not(target_os = "espidf"))]
    let (case, cut) = {
        let mut args = std::env::args().skip(1);
        let mut next = || {
            args.next()
                .map(|x| x.parse::<u8>().expect("case and cut must be decimal"))
                .unwrap_or(0)
        };
        let ids = (next(), next());
        assert!(args.next().is_none());
        ids
    };
    #[cfg(target_os = "espidf")]
    let (case, cut) = (0u8, 0u8);
    match (case, cut) {
        (0, 0) => model::ordinary(2563),
        (1, 0) => model::ordinary(86400),
        (2..=16, 0..=2) => {
            let scenario = match (case - 2) % 3 {
                0 => model::Case::Forward,
                1 => model::Case::Reverse,
                _ => model::Case::Stale,
            };
            let copy = ((case - 2) / 3).checked_sub(1).map(usize::from);
            model::mixed(scenario, copy, cut)
        }
        _ => panic!("unknown F06a case or interruption"),
    }
}
