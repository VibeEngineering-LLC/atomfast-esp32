//! Serialized BLE and settings owner. A settings transaction may run only
//! between journal handoffs. Keep page and settings scratch outside the stack.
use crate::{
    discovery::{Context, Failure, Gateway, Reply, Scanner, Step},
    media::{Flash, Media},
    radio_task::{Action, Driver, Task},
    settings::{self, Active},
};
use atomfast_core::afm::Page;

pub struct Owner<D, S, F> {
    gateway: Gateway<D, S>,
    media: Media<F>,
    active: Option<Active>,
}
#[derive(Debug, PartialEq)]
pub enum Error<D, F> {
    Link(Failure<D>),
    Settings(settings::Error<F>),
}
#[derive(Debug, PartialEq)]
#[must_use]
pub enum Event {
    Link(Step),
    Bound(u64),
    Forgotten,
    NeedsInitialSettings,
}
pub enum Buffer<'a> {
    /// A verified complete factory record, with a reserved zero BLE prefix.
    Initial(&'a mut [u8]),
    /// Scratch only. Never initialize erased settings from this buffer.
    Scratch(&'a mut [u8]),
}
impl<D: Driver, S: Scanner, F: Flash> Owner<D, S, F> {
    /// Called once immediately after verified restore and before radio start.
    pub fn attach(
        mut gateway: Gateway<D, S>,
        media: Media<F>,
        active: Option<Active>,
    ) -> Option<Self> {
        let radio = gateway.radio()?;
        if !radio.scan_allowed()
            || radio.committed_peer() != active.and_then(|a| a.peer)
            || radio.selection()
                != active.map_or(
                    crate::config::Selection {
                        revision: 0,
                        device: None,
                    },
                    |a| a.selection,
                )
        {
            return None;
        }
        Some(Self {
            gateway,
            media,
            active,
        })
    }
    pub fn active(&self) -> Option<Active> {
        self.active
    }
    pub fn post(&mut self, now: u64, path: &str, body: &[u8], ctx: Context) -> Reply {
        self.gateway.post(now, path, body, ctx)
    }
    pub fn candidates(&self, now: u64, dst: &mut [u8]) -> Option<usize> {
        self.gateway.render_candidates(now, dst)
    }
    /// Borrow both handles only for the outstanding journal transaction.
    /// The caller must verify durable publication before acknowledging it.
    pub fn journal(&mut self, ticket: u64) -> Option<(&mut Task<D>, &mut Media<F>)> {
        let task = self.gateway.radio()?;
        (task.pending()?.ticket == ticket).then_some((task, &mut self.media))
    }
    pub fn turn(
        &mut self,
        now: u64,
        buf: Buffer<'_>,
        page: &mut Page,
    ) -> Result<Event, Error<D::Error, F::Error>> {
        let expected = self.active.map_or(0, |v| v.generation);
        let step = self.gateway.poll(now).map_err(Error::Link)?;
        match step {
            Step::Radio(Action::Confirm(ticket)) => {
                let bytes = match (self.active, buf) {
                    (None, Buffer::Initial(v)) | (Some(_), Buffer::Scratch(v)) => v,
                    (None, Buffer::Scratch(_)) => return Ok(Event::NeedsInitialSettings),
                    (Some(_), Buffer::Initial(_)) => {
                        return Err(Error::Settings(settings::Error::Conflict))
                    }
                };
                let active = self
                    .gateway
                    .confirm(ticket, expected, &mut self.media, bytes, page)
                    .map_err(Error::Settings)?;
                self.active = Some(active);
                Ok(Event::Bound(ticket))
            }
            Step::Forget => {
                let Buffer::Scratch(bytes) = buf else {
                    return Err(Error::Settings(settings::Error::Conflict));
                };
                if let Some(active) = self
                    .gateway
                    .finish_forget(expected, &mut self.media, bytes, page)
                    .map_err(Error::Settings)?
                {
                    self.active = Some(active);
                }
                Ok(Event::Forgotten)
            }
            other => Ok(Event::Link(other)),
        }
    }
}
