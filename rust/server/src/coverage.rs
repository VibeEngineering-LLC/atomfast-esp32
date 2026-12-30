//! Derived coverage for a single (instance, stream) snapshot. Rebuild after
//! reconciliation. The caller supplies verified identities, wins over old
//! versions, composite receipts and an independently proven scan boundary.
//! This projection never grants delivery or turns an estimated gap into loss.
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Main,
    Part,
    Cancelled,
    Expired,
    Inapplicable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fact {
    Confirmed(Kind),
    /// Known parent with incomplete evidence for the full result.
    Incomplete,
    /// Final copy of an issued position proven lost.
    Lost(Kind),
    /// Evidence of a reservation only. No issued number inferred.
    Reserved,
    Unknown,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub first: u64,
    pub last: u64,
    pub fact: Fact,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Bounds,
    Conflict,
    MissingEvidence,
}
#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    pub upper: u64,
    pub examined: u64,
    pub prefix: u64,
    pub confirmed: u64,
    pub registrations: u64,
    pub parts: u64,
    pub lost: u64,
    pub lost_parts: u64,
    pub incomplete: u64,
    pub unknown: u64,
    pub reserved_unknown: u64,
    pub cancelled: u64,
    pub expired: u64,
    pub inapplicable: u64,
    pub spans: Vec<Span>,
}

/// Inclusive intervals. Split only at supplied boundaries, even for large
/// reserved blocks. Reservations cannot overwrite a stronger fact.
pub fn project(
    upper: u64,
    examined: u64,
    evidence: impl IntoIterator<Item = Span>,
) -> Result<Report, Error> {
    if examined > upper {
        return Err(Error::Bounds);
    }
    let mut runs = BTreeMap::new();
    if examined != 0 {
        runs.insert(1, Fact::Unknown);
    }
    for Span { first, last, fact } in evidence {
        if first == 0 || last < first || last > examined {
            return Err(Error::Bounds);
        }
        if fact == Fact::Unknown {
            return Err(Error::MissingEvidence);
        }
        for point in [Some(first), last.checked_add(1)].into_iter().flatten() {
            if point <= examined {
                let previous = *runs.range(..=point).next_back().ok_or(Error::Bounds)?.1;
                runs.insert(point, previous);
            }
        }
        for (_, old) in runs.range_mut(first..=last) {
            if matches!(old, Fact::Unknown | Fact::Reserved) {
                *old = fact;
            } else if fact != Fact::Reserved && *old != fact {
                return Err(Error::Conflict);
            }
        }
    }
    let mut out = Report {
        upper,
        examined,
        ..Report::default()
    };
    let mut runs = runs.into_iter().peekable();
    while let Some((first, fact)) = runs.next() {
        let last = runs.peek().map_or(examined, |(next, _)| next - 1);
        let n = last - first + 1;
        match fact {
            Fact::Reserved | Fact::Unknown => {
                out.unknown += n;
                if fact == Fact::Reserved {
                    out.reserved_unknown += n;
                }
            }
            Fact::Incomplete => {
                out.registrations += n;
                out.incomplete += n;
            }
            Fact::Confirmed(kind) | Fact::Lost(kind) => {
                if kind == Kind::Part {
                    out.parts += n;
                } else {
                    out.registrations += n;
                }
                if matches!(fact, Fact::Lost(_)) {
                    out.lost += n;
                    if kind == Kind::Part {
                        out.lost_parts += n;
                    }
                } else {
                    if out.prefix == first - 1 {
                        out.prefix = last;
                    }
                    out.confirmed += n;
                    match kind {
                        Kind::Cancelled => out.cancelled += n,
                        Kind::Expired => out.expired += n,
                        Kind::Inapplicable => out.inapplicable += n,
                        _ => {}
                    }
                }
            }
        }
        if let Some(prev) = out.spans.last_mut() {
            if prev.fact == fact {
                prev.last = last;
                continue;
            }
        }
        out.spans.push(Span { first, last, fact });
    }
    Ok(out)
}
