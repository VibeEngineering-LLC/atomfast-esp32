//! C2 measurement reads, af_meas_http.c, pairs 85, 87, 88.
//! The caller resolves id 0 and takes the run and rows from one snapshot.

#[derive(Debug, PartialEq)]
pub struct Query {
    pub id: u64,
    pub kind: Kind,
    pub limit: usize,
    pub selection: Selection,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Selection {
    All,
    Unknown,
    /// Inclusive sequence numbers of parent records.
    Seq {
        first: u64,
        last: u64,
        boot: Option<u64>,
    },
    /// Half-open interval of attempt completion times in UTC microseconds.
    Utc {
        from: i64,
        to: i64,
    },
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Kind {
    Runs,
    Rows,
    Csv,
    Full,
}
impl Query {
    pub fn range(&self, total: usize) -> core::ops::Range<usize> {
        total.saturating_sub(self.limit)..total
    }
}

pub fn parse(path: &str) -> Option<Query> {
    if path == "/api/meas" {
        return Some(Query {
            id: 0,
            kind: Kind::Runs,
            limit: usize::MAX,
            selection: Selection::All,
        });
    }
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    // The C2 query buffer includes a terminating NUL. Never silently replace
    // a truncated query by defaults.
    let full = route == "/api/meas/results.v1.csv";
    let csv = full || route == "/api/meas/results.csv";
    let max_len = if csv { 128 } else { 63 };
    if (!csv && route != "/api/meas/results") || query.len() > max_len {
        return None;
    }
    let mut id = None;
    let mut limit = None;
    let (mut first, mut last, mut boot) = (None, None, None);
    let (mut from, mut to) = (None, None);
    let mut unknown = false;
    if !query.is_empty() {
        for pair in query.split('&') {
            let (key, text) = pair.split_once('=')?;
            let wide = full || (csv && key != "id");
            if !(1..=if wide { 20 } else { 10 }).contains(&text.len())
                || !text.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let value = text.parse::<u64>().ok()?;
            if !wide && value > u64::from(u32::MAX) {
                return None;
            }
            match key {
                "id" if id.is_none() => id = Some(value),
                "unknown" if full && !unknown && text == "1" => unknown = true,
                "first" if csv && first.is_none() && value != 0 => first = Some(value),
                "last" if csv && last.is_none() && value != 0 => last = Some(value),
                "boot" if csv && boot.is_none() && value != 0 => boot = Some(value),
                "from_us" if csv && from.is_none() => from = Some(i64::try_from(value).ok()?),
                "to_us" if csv && to.is_none() => to = Some(i64::try_from(value).ok()?),
                "limit" if !csv && limit.is_none() && (1..=1000).contains(&value) => {
                    limit = Some(value as usize);
                }
                _ => return None,
            }
        }
    }
    let selection = match (first, last, boot, from, to, unknown) {
        (None, None, None, None, None, false) => Selection::All,
        (None, None, None, None, None, true) => Selection::Unknown,
        (Some(first), Some(last), boot, None, None, false) if first <= last => {
            Selection::Seq { first, last, boot }
        }
        (None, None, None, Some(from), Some(to), false) if from < to => Selection::Utc { from, to },
        _ => return None,
    };
    Some(Query {
        selection,
        id: id.unwrap_or(0),
        kind: if full {
            Kind::Full
        } else if csv {
            Kind::Csv
        } else {
            Kind::Rows
        },
        limit: if csv {
            usize::MAX
        } else {
            limit.unwrap_or(100)
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_87_returns_only_the_last_row() {
        let q = parse("/api/meas/results?id=1&limit=1").unwrap();
        assert_eq!(
            q,
            Query {
                kind: Kind::Rows,
                id: 1,
                limit: 1,
                selection: Selection::All,
            }
        );
        assert_eq!(q.range(2), 1..2);
        assert_eq!(q.range(0), 0..0);
        assert_eq!(q.range(usize::MAX), usize::MAX - 1..usize::MAX);
        assert!(parse("/api/meas/results?id=1&limit=0").is_none());
    }

    #[test]
    fn defaults_bounds_and_parameter_order() {
        for path in [
            "/api/meas/results",
            "/api/meas/results?",
            "/api/meas/results?id=0",
        ] {
            let q = parse(path).unwrap();
            assert_eq!(
                q,
                Query {
                    kind: Kind::Rows,
                    id: 0,
                    limit: 100,
                    selection: Selection::All,
                }
            );
            assert_eq!(q.range(99), 0..99);
            assert_eq!(q.range(100), 0..100);
            assert_eq!(q.range(101), 1..101);
        }
        let q = parse("/api/meas/results?limit=1000&id=4294967295").unwrap();
        assert_eq!(q.id, u64::from(u32::MAX));
        assert_eq!(q.range(1001), 1..1001);
        assert_eq!(parse("/api/meas/results?limit=001").unwrap().limit, 1);
    }

    #[test]
    fn malformed_or_ambiguous_queries_never_fall_back_to_defaults() {
        for path in [
            "/api/meas/results.csv?id=1&limit=2",
            "/api/meas/results/?id=1",
            "/api/meas/results?id=1&id=1",
            "/api/meas/results?limit=1&limit=2",
            "/api/meas/results?offset=0",
            "/api/meas/results?limit=1001",
            "/api/meas/results?id=4294967296",
            "/api/meas/results?id=00000000001",
            "/api/meas/results?limit=18446744073709551616",
            "/api/meas/results?id=1&",
            "/api/meas/results?id=1&&limit=2",
            "/api/meas/results?id",
            "/api/meas/results?id=",
            "/api/meas/results?id=-1",
            "/api/meas/results?id=+1",
            "/api/meas/results?id=1.0",
            "/api/meas/results?id=%31",
            "/api/meas/results?id=1?limit=2",
            "/api/meas/results?id=1#2",
        ] {
            assert_eq!(parse(path), None, "{path}");
        }
    }

    #[test]
    fn csv_exports_the_entire_snapshot() {
        let q = parse("/api/meas/results.csv?id=1").unwrap();
        assert_eq!(q.kind, Kind::Csv);
        assert_eq!(q.selection, Selection::All);
        assert_eq!(q.range(3000), 0..3000);
        assert_eq!(parse("/api/meas/results.csv").unwrap().id, 0);
    }

    #[test]
    fn both_csv_routes_accept_wide_bounds_and_preserve_id_width() {
        extern crate std;
        for suffix in ["csv", "v1.csv"] {
            let read = |s: &str| parse(&std::format!("/api/meas/results.{suffix}?{s}"));
            let q = read("last=18446744073709551615&boot=18446744073709551615&id=4294967295&first=4294967296").unwrap();
            assert_eq!(q.id, u64::from(u32::MAX));
            assert_eq!(
                q.selection,
                Selection::Seq {
                    first: 1 << 32,
                    last: u64::MAX,
                    boot: Some(u64::MAX),
                }
            );
            assert_eq!(
                read("first=1&last=1").unwrap().selection,
                Selection::Seq {
                    first: 1,
                    last: 1,
                    boot: None
                }
            );
            assert_eq!(
                read("to_us=9223372036854775807&from_us=0")
                    .unwrap()
                    .selection,
                Selection::Utc {
                    from: 0,
                    to: i64::MAX
                }
            );
            assert_eq!(
                read("id=18446744073709551615").is_some(),
                suffix == "v1.csv"
            );
        }
        assert_eq!(parse("/api/meas").unwrap().selection, Selection::All);
    }

    #[test]
    fn unknown_is_exclusive_and_full_csv_only() {
        let q = parse("/api/meas/results.v1.csv?id=1&unknown=1").unwrap();
        assert_eq!((q.id, q.selection), (1, Selection::Unknown));
        for path in [
            "/api/meas/results?unknown=1",
            "/api/meas/results.csv?id=1&unknown=1",
            "/api/meas/results.v1.csv?unknown=01",
            "/api/meas/results.v1.csv?unknown=0",
            "/api/meas/results.v1.csv?unknown=2",
            "/api/meas/results.v1.csv?unknown=1&unknown=1",
            "/api/meas/results.v1.csv?unknown=1&boot=1",
            "/api/meas/results.v1.csv?first=1&last=1&unknown=1",
            "/api/meas/results.v1.csv?unknown=1&from_us=0&to_us=1",
        ] {
            assert_eq!(parse(path), None, "{path}");
        }
    }

    #[test]
    fn reject_incomplete_mixed_duplicate_or_overflowing_selections() {
        extern crate std;
        for suffix in ["csv", "v1.csv"] {
            for s in [
                "boot=1",
                "first=1",
                "last=1",
                "from_us=0",
                "to_us=1",
                "first=0&last=1",
                "first=1&last=0",
                "first=2&last=1",
                "first=1&last=1&boot=0",
                "from_us=2&to_us=2",
                "from_us=3&to_us=2",
                "from_us=-1&to_us=2",
                "from_us=0&to_us=2&boot=1",
                "first=1&last=2&from_us=0&to_us=2",
                "first=1&last=2&to_us=2",
                "first=1&first=1&last=2",
                "first=1&last=2&last=2",
                "first=1&last=2&boot=1&boot=1",
                "from_us=0&from_us=0&to_us=2",
                "from_us=0&to_us=2&to_us=2",
                "from_us=0&to_us=9223372036854775808",
                "first=1&last=18446744073709551616",
                "first=1&last=2&boot=18446744073709551616",
                "id=18446744073709551616",
            ] {
                let path = std::format!("/api/meas/results.{suffix}?{s}");
                assert_eq!(parse(&path), None, "{path}");
            }
            let long = std::format!(
                "/api/meas/results.{suffix}?first=1&last={}",
                "9".repeat(116)
            );
            assert!(parse(&long).is_none());
        }
        assert!(parse("/api/meas/results?first=1&last=2").is_none());
        assert!(parse("/api/meas/results?from_us=0&to_us=1").is_none());
    }
}
