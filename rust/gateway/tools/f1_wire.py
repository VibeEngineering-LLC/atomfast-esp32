"""Single-use F1 serial sessions. Never opens, enumerates or resets a device.

The external mode owner verifies authorization, exclusive custody and routing,
closes ROM handles before switching, provides an already configured raw UART
and confirms holding before a new ROM read. The PC does not infer delivery
from a successful host write. A separate operational check remains mandatory.
"""
from struct import pack, unpack
from time import monotonic_ns
from typing import Protocol

from f1_install import digest
from f1_journal import Stop, _require
from f1_stage import Kit, Target
from f1_start import FirstBoot


class Modes(Protocol):
    def enter_service(self, kit: Kit):
        """Return the sole prepared 115200 8N1 stream for this verified kit."""
        ...

    def hold(self) -> Target:
        """Stop service, close its stream and attest to restored ROM ownership."""
        ...

    def boot(self, release: bytes):
        """Release once. Return stream and absolute command time in PC microseconds."""
        ...


def now_us():
    return monotonic_ns() // 1000


def duration(size):
    """Minimum integral microseconds for 8N1 including start and stop bits."""
    return (size * 10_000_000 + 115199) // 115200


class _Wire:
    def __init__(self, stream, clock):
        self.stream, self.clock = stream, clock
        self.last = 0
        _require(stream.is_open and (stream.baudrate,stream.bytesize,stream.parity,stream.stopbits)
                 == (115200,8,"N",1) and not (stream.xonxoff or stream.rtscts or stream.dsrdtr))

    def time(self):
        value = self.clock()
        _require(type(value) is int and self.last <= value < 2**64)
        self.last = value
        return value

    def read(self, size, deadline):
        remaining = deadline - self.time()
        _require(remaining > 0)
        self.stream.timeout = remaining / 1_000_000
        data = self.stream.read(size)
        _require(type(data) is bytes and len(data) == size and self.time() <= deadline)
        return data

    def send(self, data, deadline):
        _require(type(data) is bytes and data and self.stream.in_waiting == 0)
        remaining = deadline - self.time()
        _require(remaining >= duration(len(data)))
        self.stream.write_timeout = remaining / 1_000_000
        _require(self.time() + duration(len(data)) <= deadline)
        _require(self.stream.write(data) == len(data))
        # No unbounded flush and no write retry. A drained host queue is
        # necessary but cannot prove delivery through the USB bridge.
        while self.stream.out_waiting:
            _require(self.time() < deadline)
        end = self.time()
        _require(end <= deadline)
        return end


class ServiceLink:
    """Use only under f1_stage.service_step, which owns frame and grant checks."""
    def __init__(self, modes: Modes, clock=now_us):
        self.modes, self.clock = modes, clock
        self.phase = "new"

    def _reply(self, plan=False):
        # src/bin/f1/wire.rs: initial wait 60 s, each nonempty chunk <2 s.
        w = self.wire
        first = w.read(1,w.time()+59_999_999)
        reply = first + w.read(255,w.time()+1_999_999)
        if plan and reply[200] == 0:
            for _ in range(2):
                reply += w.read(4096,w.time()+1_999_999)
        _require(w.stream.in_waiting == 0)
        self.received = w.time()
        return reply

    def start(self, kit):
        _require(self.phase == "new")
        self.phase = "failed"
        self.wire = _Wire(self.modes.enter_service(kit),self.clock)
        hello = self._reply()
        self.phase = "bind"
        return hello

    def exchange(self, packet):
        permitted = {"bind":(b"bind-v1",), "bound":(b"pair-v1",b"plan-v1",b"select-v1",b"accept-v1"),
                     "paired":(b"create-v1",b"resume-v1")}
        phase, self.phase = self.phase, "failed"
        _require(phase in permitted and type(packet) is bytes)
        cmd = packet[:16].rstrip(b"\0")
        _require(cmd in permitted[phase] and len(packet) == (8448 if cmd == b"pair-v1" else 256))
        w = self.wire
        w.send(packet,min(self.received+59_999_999,w.time()+1_999_999))
        reply = self._reply(cmd == b"plan-v1")
        if reply[200] == 0:
            self.phase = {b"bind-v1":"bound",b"pair-v1":"paired"}.get(cmd,"done")
        return reply

    def stop(self):
        _require(self.phase not in ("new","closed"))
        self.phase = "closed"
        return self.modes.hold()


class WireBoot(FirstBoot):
    """P3 journal with separate durable READY and host-ACK observations.

    D consumes the transport attempt before the boot command. Y records proof
    that READY was already saved within 40 s. K means only that the host queue
    drained on time. X leaves the exchange incomplete, without deleting Y.
    An interrupted D with no terminal event never authorizes another boot.
    """
    def _load(self):
        self._started = self._failed = self.ready_saved = self.host_ack_complete = False
        super()._load()

    def _apply(self, tag, payload):
        if tag == b"D":
            _require(not self._started and self._stage == "request" and payload == digest(self._packet))
            self._started = True
            return
        if tag in (b"Y", b"K", b"X"):
            _require(self._started and not self._failed and not self.host_ack_complete)
            if tag == b"X":
                _require(payload == digest(self._packet))
                self._failed = True
                return
            _require(self._stage == "done" and len(payload) == 8)
            value, = unpack("<Q",payload)
            _require(self._last <= value <= 40_000_000)
            if tag == b"Y":
                _require(not self.ready_saved)
                self.ready_saved = True
            else:
                _require(self.ready_saved and value <= 39_500_000)
                self.host_ack_complete = True
            self._last = value
            return
        if tag == b"W":
            _require(self._started and not self._failed)
        super()._apply(tag,payload)

    def exchange(self, *args, **kwargs):
        raise Stop("wire session owns the exchange")

    def outcome(self):
        row = super().outcome()
        return "X" if row == "W3" and not self.ready_saved else row

    def run(self, modes: Modes, clock=now_us):
        """Start once from a live, durably prepared FirstBoot.release only."""
        _require(self._live and self._stage == "request" and not self._started)
        self._live = False
        self._commit(b"D",digest(self._packet))
        try:
            stream, origin = modes.boot(self.checkpoint.release)
            w = _Wire(stream,clock)
            _require(type(origin) is int and 0 <= origin <= w.time())
            self._live = True
            # Earliest possible UART opening is the boot command. Taking that
            # as zero may reject a valid exchange, never extend W's window.
            # f1_window.rs, idf_f1_start.rs: 0.5, 4.5, 5.5 and 39.5 s from UART.
            for phase,size,limit in (("request",8,499_999),("enter",128,4_500_000),
                                     ("base",125,4_500_000),("register",133,5_500_000),
                                     ("enable",133,5_500_000),("ready",128,40_000_000)):
                _require(self._stage == phase)
                packet = w.read(size,origin+limit)
                elapsed = w.time()-origin
                reply = super().exchange(packet,elapsed,opened=0 if phase=="request" else None)
                now = w.time()-origin
                _require(now <= limit)
                if phase == "ready":
                    self._commit(b"Y",pack("<Q",now))
                    limit = 39_500_000
                if reply is not None:
                    end = w.send(reply,origin+limit)
                    if phase == "ready":
                        self._commit(b"K",pack("<Q",end-origin))
            return self.outcome()
        except BaseException:
            self._live = False
            if self._usable and not self.host_ack_complete:
                self._commit(b"X",digest(self._packet))
            raise
