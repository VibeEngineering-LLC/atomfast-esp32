//! One in-flight exchange on a dedicated authenticated stream. The owner
//! keeps the journal free during I/O and discards the stream on loss.
use crate::{batch_http, cold::dispatch::Route};
use atomfast_core::{batch, exchange::Attempt, pg};

/// A call must never wait. None means would-block, zero means EOF or error.
/// The connection reports the current authorization and monotonic time.
pub trait Stream {
    fn active(&self) -> Option<Attempt>;
    fn now_us(&self) -> u64;
    fn send(&mut self, bytes: &[u8]) -> Option<usize>;
    fn read(&mut self, bytes: &mut [u8]) -> Option<usize>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    Complete,
    Lost,
}

pub struct Flight<'a, S> {
    stream: S,
    frames: [&'a [u8]; 3],
    rx: &'a mut [u8; batch_http::RESPONSE],
    used: usize,
    index: usize,
    sent: Attempt,
    route: Route,
    count: usize,
    deadline: u64,
    state: State,
}
impl<'a, S: Stream> Flight<'a, S> {
    /// Frames come from delivery_request or a committed manifest reservation.
    pub fn new(
        stream: S,
        sent: Attempt,
        route: Route,
        frames: [&'a [u8]; 3],
        rx: &'a mut [u8; batch_http::RESPONSE],
        deadline: u64,
    ) -> Option<Self> {
        let body = frames[1];
        let count = usize::from(*body.get(123)?);
        if !body.starts_with(&batch::request_header(&sent, count, body.len())?) {
            return None;
        }
        match route {
            Route::Postgres => {
                let mut h = [0; 19];
                if frames != pg::bind(&sent, body, &mut h)? {
                    return None;
                }
            }
            Route::Http => {
                let host = frames[0].strip_prefix(b"POST /v1/batches HTTP/1.1\r\nHost: ")?;
                let host =
                    core::str::from_utf8(&host[..host.iter().position(|&x| x == 13)?]).ok()?;
                let mut h = [0; batch_http::OVERHEAD];
                if frames[0] != batch_http::post_header(host, body.len(), &mut h)?
                    || !frames[2].is_empty()
                {
                    return None;
                }
            }
        }
        Some(Self {
            stream,
            frames,
            rx,
            used: 0,
            index: 0,
            sent,
            route,
            count,
            deadline,
            state: State::Pending,
        })
    }
    fn payload(&self) -> Result<Option<&[u8]>, ()> {
        let bytes = &self.rx[..self.used];
        let a = &self.sent;
        match self.route {
            Route::Http => batch_http::payload(Some(a), a, self.count, bytes).map_err(|_| ()),
            Route::Postgres => pg::reply(Some(a), a, self.count, bytes).map_err(|_| ()),
        }
    }
    fn live(&self) -> bool {
        self.stream.now_us() < self.deadline && self.stream.active() == Some(self.sent)
    }
    pub fn poll(&mut self) -> State {
        if self.state != State::Pending {
            return self.state;
        }
        self.state = State::Lost;
        if !self.live() {
            return self.state;
        }
        while self.index < 3 && self.frames[self.index].is_empty() {
            self.index += 1
        }
        let next = if self.index < 3 {
            let frame = self.frames[self.index];
            match self.stream.send(frame) {
                None => State::Pending,
                Some(n) if n > 0 && n <= frame.len() => {
                    self.frames[self.index] = &frame[n..];
                    State::Pending
                }
                _ => State::Lost,
            }
        } else {
            match self.stream.read(&mut self.rx[self.used..]) {
                None => State::Pending,
                Some(n) if n > 0 && n <= self.rx.len() - self.used => {
                    self.used += n;
                    match self.payload() {
                        Ok(Some(_)) => State::Complete,
                        Ok(None) if self.used < self.rx.len() => State::Pending,
                        _ => State::Lost,
                    }
                }
                _ => State::Lost,
            }
        };
        if self.live() {
            self.state = next
        }
        self.state
    }
    /// Return a complete envelope for receive_delivery, or just the binary
    /// body for finish_manifest. Both consumers recheck the grant on commit.
    pub fn response(self) -> Option<(S, &'a [u8], &'a [u8])> {
        if self.state != State::Complete || !self.live() {
            return None;
        }
        let bytes = &self.rx[..self.used];
        let a = &self.sent;
        let body = match self.route {
            Route::Http => batch_http::payload(Some(a), a, self.count, bytes).ok()??,
            Route::Postgres => pg::reply(Some(a), a, self.count, bytes).ok()??,
        };
        Some((self.stream, bytes, body))
    }
}
