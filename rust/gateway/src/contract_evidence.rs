//! §16, rows 11 and 12. AFG1 establishes a lease. A batch response
//! echoes the sender's envelope version. Neither describes the mandatory
//! operations/kinds of this installation for both images (К32).
use crate::{
    batch_http,
    cold::dispatch::Route,
    delivery,
    pg_bridge::{Mailbox, Reply},
    update_owner::Binding,
};
use atomfast_core::{
    exchange::{Kind, Outcome, Position},
    pg::{self, grant::Scope},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unavailable,
    Rejected,
    GrantOnly,
    /// Observed envelope byte 120, never an M1CP capability.
    RawEnvelope(u8),
    #[cfg(test)]
    Simulated(u32),
}
impl State {
    pub(crate) fn mask(self) -> Option<u32> {
        match self {
            Self::Unavailable | Self::Rejected | Self::GrantOnly | Self::RawEnvelope(_) => None,
            #[cfg(test)]
            Self::Simulated(mask) => Some(mask),
        }
    }
}

/// Borrow only the issuing mailbox. A diagnostic sample is optional.
/// Never send a probe, hold a transaction or consume a journal reply here.
pub struct Channel<'a> {
    mail: &'a Mailbox,
    raw: Option<(&'a Reply, &'a [Position])>,
}
impl<'a> Channel<'a> {
    pub fn grant(mail: &'a Mailbox) -> Self {
        Self { mail, raw: None }
    }
    /// The owner supplies the matching outstanding positions and complete
    /// response from this mailbox, before releasing the attempt.
    pub fn raw(mail: &'a Mailbox, reply: &'a Reply, positions: &'a [Position]) -> Self {
        Self {
            mail,
            raw: Some((reply, positions)),
        }
    }
    fn inspect(&self, now: u64, route: Route, installation: Scope) -> State {
        let Some(scope) = self.mail.live_scope(now) else {
            return State::Unavailable;
        };
        if self.mail.route() != route
            || scope.target == [0; 24]
            || scope.generation == 0
            || scope.revision == 0
            || scope
                != (Scope {
                    worker: scope.worker,
                    ..installation
                })
        {
            return State::Rejected;
        }
        let Some((reply, positions)) = self.raw else {
            return State::GrantOnly;
        };
        let sent = &reply.sent;
        let active = self.mail.active(*sent, now);
        if active.as_ref() != Some(sent)
            || positions
                .iter()
                .any(|p| p.instance != scope.instance || p.kind != Kind::Raw)
        {
            return State::Rejected;
        }
        let body = match route {
            Route::Postgres => pg::reply(active.as_ref(), sent, positions.len(), &reply.envelope)
                .ok()
                .flatten(),
            Route::Http => {
                batch_http::payload(active.as_ref(), sent, positions.len(), &reply.envelope)
                    .ok()
                    .flatten()
            }
        };
        let Some(body) = body else {
            return State::Rejected;
        };
        let Ok(rows) = delivery::match_reply(active.as_ref(), sent, positions, body) else {
            return State::Rejected;
        };
        if rows[..positions.len()]
            .iter()
            .all(|v| matches!(v, Some(Outcome::Stored | Outcome::Witnessed)))
        {
            State::RawEnvelope(body[120])
        } else {
            State::Rejected
        }
    }
}

/// One synchronous snapshot for this authenticated operation, W and C.
/// The trusted owner must sample the monotonic clock and borrow current
/// channels anew for each call to Facts::inventory. Never cache a snapshot.
pub struct Evidence<'a> {
    binding: Binding<'a>,
    now: u64,
    paths: [Option<Channel<'a>>; 2],
    #[cfg(test)]
    fixture: Option<[Option<u32>; 2]>,
}
impl<'a> Evidence<'a> {
    pub fn new(
        binding: Binding<'a>,
        now: u64,
        database: Option<Channel<'a>>,
        service: Option<Channel<'a>>,
    ) -> Self {
        Self {
            binding,
            now,
            paths: [database, service],
            #[cfg(test)]
            fixture: None,
        }
    }
    pub(crate) fn inspect(&self, current: Binding<'_>, installation: Option<Scope>) -> [State; 2] {
        if current != self.binding || !current.valid() {
            return [State::Rejected; 2];
        }
        #[cfg(test)]
        if let Some(rows) = self.fixture {
            return rows.map(|v| v.map_or(State::Unavailable, State::Simulated));
        }
        core::array::from_fn(|i| {
            let Some(path) = &self.paths[i] else {
                return State::Unavailable;
            };
            let Some(scope) = installation else {
                return State::Rejected;
            };
            path.inspect(self.now, [Route::Postgres, Route::Http][i], scope)
        })
    }
    #[cfg(test)]
    pub(crate) fn fixture(binding: Binding<'a>, rows: [Option<u32>; 2]) -> Self {
        Self {
            fixture: Some(rows),
            ..Self::new(binding, 0, None, None)
        }
    }
}
#[cfg(test)]
#[path = "contract_evidence_tests.rs"]
mod tests;
