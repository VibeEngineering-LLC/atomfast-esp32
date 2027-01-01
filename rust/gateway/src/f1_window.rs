//! F1 early UART window. Length selection alone never grants write access.
//! The caller supplies elapsed times of fully received bytes from one clock.
const CLOSE_US: u64 = 500_000;
const OBS: usize = 119;
const RELEASE: usize = 128 + 256 + 32 + OBS;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Inspect,
    Release,
}

impl Mode {
    pub const fn request(self) -> &'static [u8; 8] {
        match self {
            Self::Inspect => b"GET-OBS\0",
            Self::Release => b"GET-REL\0",
        }
    }
    const fn expected(self) -> usize {
        match self {
            Self::Inspect => OBS,
            Self::Release => RELEASE,
        }
    }
}

#[must_use]
#[derive(Debug, Eq, PartialEq)]
pub enum Decision<'a> {
    Normal,
    Verify(&'a [u8]),
    Stop,
}

pub struct Window {
    buf: [u8; RELEASE],
    len: usize,
    last_us: u64,
    mode: Mode,
    closed: bool,
}

impl Window {
    pub const fn new(mode: Mode) -> Self {
        Self {
            buf: [0; RELEASE],
            len: 0,
            last_us: 0,
            mode,
            closed: false,
        }
    }
    pub fn byte(&mut self, elapsed_us: u64, value: u8) {
        if self.closed {
            return;
        }
        if elapsed_us < self.last_us {
            self.fault();
            return;
        }
        self.last_us = elapsed_us;
        if elapsed_us >= CLOSE_US {
            return;
        }
        if self.len == self.mode.expected() {
            self.fault();
            return;
        }
        self.buf[self.len] = value;
        self.len += 1;
    }

    /// A timer error, bad byte, overrun or ambiguous timestamp ends this attempt.
    pub fn fault(&mut self) {
        self.closed = true;
    }

    pub fn finish(&mut self, elapsed_us: u64) -> Decision<'_> {
        let was_closed = core::mem::replace(&mut self.closed, true);
        if was_closed || elapsed_us < CLOSE_US || elapsed_us < self.last_us {
            return Decision::Stop;
        }
        if self.len == 0 && self.mode == Mode::Inspect {
            Decision::Normal
        } else if self.len == self.mode.expected() {
            Decision::Verify(&self.buf[..self.len])
        } else {
            Decision::Stop
        }
    }
}

/// Independently read and verified before opening the UART window. The
/// adapter must not create this from the host's proposed identity or hashes.
pub struct Startup {
    pub working: [u8; 32],
    pub selected: [u8; 32],
    pub journal: [u8; 32],
    pub board: [u8; 6],
    pub instance: [u8; 24],
    pub generation: u64,
    pub boot: u64,
    /// Supplied only for exact V, A operation 0 and slot zero at first boot.
    pub first: Option<FirstBoot>,
    /// Separately authorized empty, bound AP fixture only.
    pub ap_fixture: bool,
}

pub struct FirstBoot {
    pub identities: [[u8; 32]; 2],
    pub media: [u8; 32],
}

impl Startup {
    pub fn mode(&self) -> Option<Mode> {
        if self.working != self.selected
            || self.working != self.journal
            || self.working == [0; 32]
            || self.working == [255; 32]
            || self.generation == 0
            || self.boot == u64::MAX
        {
            return None;
        }
        match (self.boot, &self.first) {
            (0, Some(_)) if self.generation == 1 => Some(Mode::Release),
            (1.., None) => Some(Mode::Inspect),
            _ => None,
        }
    }
}

/// An adapter owns the single UART, checks exact lengths, link continuity
/// and deadlines, and supplies an independent projection from local reads.
/// None includes an incomplete, ambiguous or duplicate acknowledgement.
/// All times are measured from the opening of the single window.
pub trait StartIo {
    fn receive(&mut self, request: &[u8; 8], window: &mut Window) -> Option<u64>;
    fn projection(&mut self) -> Option<[u8; 32]>;
    fn exchange(&mut self, sent: &[u8], reply: &mut [u8], deadline_us: u64) -> Option<u64>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum View {
    Afo1,
    F1ap,
}

/// RAM-only, single-use authorization. Never persist across reset.
#[must_use]
pub struct Permit {
    event: Option<[u8; 128]>,
    observation: Option<[u8; OBS]>,
    generation: u64,
    boot: u64,
    last_us: u64,
}

fn exchange<const N: usize>(
    io: &mut impl StartIo,
    sent: &[u8; N],
    tag: &[u8],
    last: u64,
    deadline: u64,
) -> Option<u64> {
    let mut reply = [0; N];
    let at = io.exchange(sent, &mut reply, deadline)?;
    ((last..=deadline).contains(&at)
        && reply.starts_with(tag)
        && reply[tag.len()..] == sent[tag.len()..])
        .then_some(at)
}

fn release(frame: &[u8], local: &Startup, first: &FirstBoot) -> Option<[u8; 128]> {
    let mut event: [u8; 128] = frame[..128].try_into().ok()?;
    let cmd = &frame[128..384];
    if &event[..8] != b"RELEASE\0"
        || event[8..16] == [0; 8]
        || event[16..24] == [0; 8]
        || event[56..62] != local.board
        || event[62..64] != [0; 2]
        || event[64..96] != local.working
        || event[96..120] != local.instance
        || event[120..] != 1u64.to_le_bytes()
        || &cmd[..16] != b"start-v1\0\0\0\0\0\0\0\0"
        || cmd[16..70] != event[8..62]
        || event[24..56] == frame[424..456]
        || cmd[70..72] != [3, 0]
        || cmd[72..104] != frame[384..416]
        || cmd[104..136] != first.identities[0]
        || cmd[136..168] != first.identities[1]
        || cmd[168..200] != first.media
        || cmd[200..] != [0; 56]
    {
        return None;
    }
    event[..8].copy_from_slice(b"ENTER\0\0\0");
    event[120..].fill(0);
    Some(event)
}

const BASE_A_US: u64 = 4_500_000;
const BASE_C_US: u64 = 5_500_000;

/// Consume the verified readback even on failure. This API never calls a
/// writer. Only the caller holding the returned permit can advance startup.
pub fn admit(local: Startup, io: &mut impl StartIo) -> Option<Permit> {
    let mode = local.mode()?;
    let mut window = Window::new(mode);
    let mut at = io.receive(mode.request(), &mut window)?;
    let boot = local.boot.checked_add(1)?;
    let mut permit = Permit {
        event: None,
        observation: None,
        generation: local.generation,
        boot,
        last_us: at,
    };
    let frame = match window.finish(at) {
        Decision::Stop => return None,
        Decision::Normal => return Some(permit),
        Decision::Verify(f) => f,
    };
    let obs: [u8; OBS] = frame[frame.len() - OBS..].try_into().ok()?;
    if at > BASE_A_US
        || obs[..8] == [0; 8]
        || obs[40..46] != local.board
        || obs[46..70] != local.instance
        || obs[70..78] != local.generation.to_le_bytes()
        || obs[78..110] != io.projection()?
        || !(obs[110] == 0 || (obs[110] == 1 && local.ap_fixture && mode == Mode::Inspect))
        || obs[111..] != boot.to_le_bytes()
    {
        return None;
    }
    if let Some(ref first) = local.first {
        let event = release(frame, &local, first)?;
        at = exchange(io, &event, b"ACK-ENT\0", at, BASE_A_US)?;
        permit.event = Some(event);
    }
    let mut request = [0; 125];
    request[..6].copy_from_slice(b"BASE-W");
    request[6..].copy_from_slice(&obs);
    permit.last_us = exchange(io, &request, b"BASE-A", at, BASE_A_US)?;
    permit.observation = Some(obs);
    Some(permit)
}

/// Verified, consecutive service-only root readbacks. A missing publication
/// or changed application data must be rejected by the readback adapter.
pub struct Transition {
    pub old: u64,
    pub new: u64,
    pub limit: u64,
    pub root: [u8; 32],
}

pub trait RegisteredIo: StartIo {
    fn boot_readback(&mut self) -> Option<u64>;
    fn transition(&mut self, code: u8) -> Option<Transition>;
    fn send_base_c(&mut self, frame: &[u8; 133], deadline_us: u64) -> Option<u64>;
    /// Must verify the running image, slot, volume, data reads and readiness.
    /// Return the remaining absolute startup deadline expressed in UART time.
    fn ready_deadline(&mut self) -> Option<u64>;
}

impl Permit {
    /// Called once after registration. Failure never authorizes a retry.
    pub fn registered(mut self, io: &mut impl RegisteredIo) -> Option<View> {
        if io.boot_readback()? != self.boot {
            return None;
        }
        let Some(obs) = self.observation else {
            return Some(View::Afo1);
        };
        let mut c = [0; 133];
        c[..6].copy_from_slice(b"BASE-C");
        c[6..76].copy_from_slice(&obs[..70]);
        // V has neither data nor an allocation boundary to reserve.
        let steps: &[u8] = if self.event.is_some() {
            &[1, 3]
        } else {
            &[1, 2, 3]
        };
        let mut registered_root = None;
        for &code in steps {
            let change = io.transition(code)?;
            if change.old != self.generation
                || change.new.checked_sub(change.old)? > 1
                || (code == 1 && change.old == change.new)
                || (self.event.is_some()
                    && (change.new != 2
                        || change.limit != 0
                        || registered_root.is_some_and(|root| root != change.root)))
            {
                return None;
            }
            registered_root = Some(change.root);
            c[76..84].copy_from_slice(&change.old.to_le_bytes());
            c[84..92].copy_from_slice(&change.new.to_le_bytes());
            c[92] = code;
            c[93..101].copy_from_slice(&change.limit.to_le_bytes());
            c[101..].copy_from_slice(&change.root);
            let at = io.send_base_c(&c, BASE_C_US)?;
            if !(self.last_us..=BASE_C_US).contains(&at) {
                return None;
            }
            self.last_us = at;
            self.generation = change.new;
        }
        if let Some(mut event) = self.event {
            let deadline = io.ready_deadline()?;
            if deadline < self.last_us {
                return None;
            }
            event[..8].copy_from_slice(b"READY\0\0\0");
            event[120..].copy_from_slice(&self.boot.to_le_bytes());
            exchange(io, &event, b"ACK-RDY\0", self.last_us, deadline)?;
        }
        Some(if obs[110] == 1 {
            View::F1ap
        } else {
            View::Afo1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Wire {
        frame: [u8; RELEASE],
        offset: usize,
        step: u8,
        echo: u8,
        late: u8,
        registered: u64,
    }

    fn fixture() -> (Startup, Wire) {
        let local = Startup {
            working: [4; 32],
            selected: [4; 32],
            journal: [4; 32],
            board: *b"BOARD1",
            instance: [b'I'; 24],
            generation: 1,
            boot: 0,
            first: Some(FirstBoot {
                identities: [[5; 32], [6; 32]],
                media: [7; 32],
            }),
            ap_fixture: false,
        };
        let mut b = [0; RELEASE];
        b[..7].copy_from_slice(b"RELEASE");
        b[8] = 9;
        b[16] = 12;
        b[24..56].fill(b'z');
        b[56..62].copy_from_slice(b"BOARD1");
        b[64..96].fill(4);
        b[96..120].fill(b'I');
        b[120] = 1;
        b[128..136].copy_from_slice(b"start-v1");
        b.copy_within(8..62, 144);
        b[198] = 3;
        b[200..232].fill(8);
        b[232..264].fill(5);
        b[264..296].fill(6);
        b[296..328].fill(7);
        b[384..416].fill(8);
        b[416] = 3;
        b[424..456].fill(b't');
        b[456..462].copy_from_slice(b"BOARD1");
        b[462..486].fill(b'I');
        b[486] = 1;
        b[494..526].fill(9);
        b[527] = 1;
        (
            local,
            Wire {
                frame: b,
                offset: 0,
                step: 0,
                echo: 0,
                late: 0,
                registered: 1,
            },
        )
    }

    impl StartIo for Wire {
        fn receive(&mut self, request: &[u8; 8], w: &mut Window) -> Option<u64> {
            assert_eq!(
                request,
                if self.offset == 0 {
                    b"GET-REL\0"
                } else {
                    b"GET-OBS\0"
                }
            );
            for b in &self.frame[self.offset..] {
                w.byte(1, *b);
            }
            Some(CLOSE_US)
        }
        fn projection(&mut self) -> Option<[u8; 32]> {
            Some([9; 32])
        }
        fn exchange(&mut self, sent: &[u8], reply: &mut [u8], deadline: u64) -> Option<u64> {
            self.step += 1;
            let (label, ack): (&[u8], &[u8]) = match self.step {
                1 => (b"ENTER\0\0\0", b"ACK-ENT\0"),
                2 => (b"BASE-W", b"BASE-A"),
                5 => (b"READY\0\0\0", b"ACK-RDY\0"),
                _ => panic!(),
            };
            assert!(sent.starts_with(label));
            if self.step == 2 {
                assert_eq!(&sent[6..], &self.frame[416..]);
            } else {
                assert_eq!(&sent[8..120], &self.frame[8..120]);
                assert_eq!(&sent[120..], &u64::from(self.step == 5).to_le_bytes());
            }
            reply.copy_from_slice(sent);
            if self.echo != self.step {
                reply[..ack.len()].copy_from_slice(ack);
            }
            Some(deadline + u64::from(self.late == self.step))
        }
    }
    impl RegisteredIo for Wire {
        fn boot_readback(&mut self) -> Option<u64> {
            Some(self.registered)
        }
        fn transition(&mut self, code: u8) -> Option<Transition> {
            Some(Transition {
                old: if code == 1 { 1 } else { 2 },
                new: 2,
                limit: 0,
                root: [4; 32],
            })
        }
        fn send_base_c(&mut self, c: &[u8; 133], deadline: u64) -> Option<u64> {
            self.step += 1;
            assert_eq!(&c[..6], b"BASE-C");
            assert_eq!(&c[6..76], &self.frame[416..486]);
            let code = if self.offset == 0 && self.step == 4 {
                3
            } else {
                self.step - 2
            };
            assert_eq!(c[92], code);
            assert_eq!(
                &c[76..84],
                &u64::from(if code == 1 { 1u8 } else { 2 }).to_le_bytes()
            );
            assert_eq!(&c[84..92], &2u64.to_le_bytes());
            assert_eq!(&c[93..101], &[0; 8]);
            Some(deadline + u64::from(self.late == self.step))
        }
        fn ready_deadline(&mut self) -> Option<u64> {
            Some(6_000_000)
        }
    }

    #[test]
    fn full_exchange_checks_acknowledgements_and_deadlines() {
        let (local, mut w) = fixture();
        assert_eq!(
            admit(local, &mut w).unwrap().registered(&mut w),
            Some(View::Afo1)
        );
        assert_eq!(w.step, 5);
        for echo in [1, 2, 5] {
            let (local, mut w) = fixture();
            w.echo = echo;
            assert_eq!(
                admit(local, &mut w).and_then(|p| p.registered(&mut w)),
                None
            );
            assert_eq!(w.step, echo);
        }
        for late in 1..=5 {
            let (local, mut w) = fixture();
            w.late = late;
            assert_eq!(
                admit(local, &mut w).and_then(|p| p.registered(&mut w)),
                None
            );
            assert_eq!(w.step, late);
        }
        let (local, mut w) = fixture();
        w.registered = 0;
        assert_eq!(admit(local, &mut w).unwrap().registered(&mut w), None);
        assert_eq!(w.step, 2);
    }

    #[test]
    fn wrong_release_never_sends_enter() {
        for i in (0..416).chain(456..535) {
            let (local, mut w) = fixture();
            w.frame[i] ^= 1;
            assert!(admit(local, &mut w).is_none(), "byte {i}");
            assert_eq!(w.step, 0);
        }
        for i in 0..3 {
            let (mut local, mut w) = fixture();
            match i {
                0 => local.selected[0] ^= 1,
                1 => local.journal[0] ^= 1,
                _ => local.generation = 2,
            }
            assert!(admit(local, &mut w).is_none());
            assert_eq!(w.step, 0);
        }
    }

    #[test]
    fn registered_start_preserves_the_selected_view() {
        for (mode, ap, result) in [
            (0, false, Some(View::Afo1)),
            (1, true, Some(View::F1ap)),
            (1, false, None),
            (2, true, None),
        ] {
            let (mut local, mut w) = fixture();
            local.first = None;
            local.boot = 1;
            local.ap_fixture = ap;
            w.frame[526] = mode;
            w.frame[527] = 2;
            w.offset = 416;
            w.step = 1;
            w.registered = 2;
            assert_eq!(
                admit(local, &mut w).and_then(|p| p.registered(&mut w)),
                result
            );
            assert_eq!(w.step, if result.is_some() { 5 } else { 1 });
        }
    }

    fn received(mode: Mode, n: usize) -> Window {
        let mut w = Window::new(mode);
        for i in 0..n {
            w.byte(CLOSE_US - 1, i as u8);
        }
        w
    }

    #[test]
    fn requests_and_empty_start() {
        assert_eq!(Mode::Inspect.request(), b"GET-OBS\0");
        assert_eq!(Mode::Release.request(), b"GET-REL\0");
        for t in [CLOSE_US, CLOSE_US + 1] {
            let mut w = Window::new(Mode::Inspect);
            w.byte(t, 9);
            assert_eq!(w.finish(t), Decision::Normal);
            w.byte(t + 1, 0);
            assert_eq!(w.finish(t + 2), Decision::Stop);
            assert_eq!(Window::new(Mode::Release).finish(t), Decision::Stop);
        }
        assert_eq!(
            Window::new(Mode::Inspect).finish(CLOSE_US),
            Decision::Normal
        );
    }

    #[test]
    fn only_complete_frames_pass_once() {
        for (mode, n) in [(Mode::Inspect, 119), (Mode::Release, 535)] {
            let mut w = received(mode, n);
            w.byte(CLOSE_US, 9);
            let Decision::Verify(frame) = w.finish(CLOSE_US) else {
                panic!()
            };
            assert_eq!(frame.len(), n);
            assert!(frame.iter().enumerate().all(|(i, &v)| v == i as u8));
            assert_eq!(w.finish(CLOSE_US), Decision::Stop);
            for length in 1..=n + 1 {
                if length == n {
                    continue;
                }
                let mut w = received(mode, length);
                w.byte(CLOSE_US, 9);
                assert_eq!(w.finish(CLOSE_US + 1), Decision::Stop);
            }
        }
    }

    #[test]
    fn clock_faults_and_early_close_are_terminal() {
        for mode in [Mode::Inspect, Mode::Release] {
            for n in [0, mode.expected()] {
                let mut w = received(mode, n);
                assert_eq!(w.finish(CLOSE_US - 1), Decision::Stop);
                assert_eq!(w.finish(CLOSE_US), Decision::Stop);
                let mut w = received(mode, n);
                w.fault();
                assert_eq!(w.finish(CLOSE_US), Decision::Stop);
                let mut w = received(mode, n);
                w.byte(CLOSE_US + 1, 0);
                assert_eq!(w.finish(CLOSE_US), Decision::Stop);
            }
            let mut w = Window::new(mode);
            w.byte(2, 1);
            for _ in 1..mode.expected() {
                w.byte(1, 0);
            }
            assert_eq!(w.finish(CLOSE_US), Decision::Stop);
        }
        assert!(core::mem::size_of::<Window>() <= 576);
    }
}
