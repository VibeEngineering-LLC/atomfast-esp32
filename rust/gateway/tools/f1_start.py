"""Offline F02 first boot only. No serial adapter, hardware grants or keys.

Pass snapshots and times come from independent test observers. The model
uses the agreed empty-volume F1B1 profile only. The physical reader, proof of
continuous ownership, permission checks and clock acquisition remain external.
"""
from dataclasses import dataclass, replace
from itertools import chain
import secrets
from struct import pack, pack_into, unpack_from

import f1_install as f
from f1_journal import Store, Stop, _append, _frame, _require


@dataclass(frozen=True)
class Pass:
    observation: dict
    projection: bytes
    digest: bytes


@dataclass(frozen=True)
class Grant:
    trial: int
    board: bytes
    instance: bytes
    working: bytes
    mode: int
    boot: int


def empty_projection(pair):
    """F1B1 V. Never project NVS, firmware, M1ID factory number or its CRC."""
    result = bytearray(128 + 5610*4160)
    pack_into("<4sI24sQ", result, 0, b"F1B1", 5610, pair[64:88], 1)
    pages = {7675: f.root(pair), 7743:pair[:4096], 7775:pair[4096:]}
    for i, n in enumerate(chain(range(19,35),range(38,64),range(2624,8192))):
        offset = 128+i*4160
        bank = state = gen = 0
        if n < 35:
            state = 4
            bank = 1 if n <= 25 or n == 33 else 2
        elif n < 64 or n in (2878,2879,3006,3007,7673,7674):
            state = 3
            if n >= 40 and n < 64:
                bank = 1 if n < 52 else 2
        elif n in pages:
            state = gen = 1
            bank = 2 if n == 7775 else 1
            body = offset + 64
            result[body:body+4096] = pages[n]
            if n != 7675:
                result[body+60:body+64] = bytes(4)
                result[body+185:body+191] = bytes(6)
        elif n == 7676:
            bank = 2
        pack_into("<IBBBxQ",result,offset,n,state,1,bank,gen)
    return bytes(result)


def registered_root(pair):
    """Exact status publication by registration::Boot::begin on empty V."""
    page = bytearray(f.root(pair))
    page[32] = 2
    page[60:64] = bytes(4)
    # Descriptor starts at 64. registration::BASE = batch::END = 1384 + 48.
    page[64+1384+48+32] = 1
    return f._seal(page)


def _event(j, pair, working):
    return pack("<8sQQ32s6s2x32s24sQ", b"RELEASE", j.number, j.attempt,
                j.challenge, j.board, working, pair[64:88], 1)


class FirstBoot(Store):
    """A single live release. Reopening can only recover a recorded outcome."""

    def _load(self):
        self._stage = None
        super()._load()

    def _paths(self):
        return tuple(self.paths[0].with_name(self.paths[0].name + suffix)
                     for suffix in (".pass1", ".pass2"))

    def _archive(self):
        for path in self._paths():
            with path.open("rb") as stream:
                data = stream.read(23337729)
                _require(len(data) == 23337728 and f.digest(data) == self._params[78:110])

    def release(self, grant, first, second):
        """Consume one model grant after two independently supplied stopped reads."""
        self._load()
        j = self.checkpoint
        _require(j.phase == "P3" and not j.issued and self._next is None and self.pair)
        _require(type(grant) is Grant and type(grant.trial) is int and 0 < grant.trial < 2**64)
        working = f.digest(self.images[1])
        _require(type(grant.mode) is int and type(grant.boot) is int and
                 grant == Grant(grant.trial, j.board, self.pair[64:88], working, 0, 1))
        _require(type(first) is Pass and type(second) is Pass and first is not second
                 and first.observation is not second.observation and first.projection is not second.projection)
        _require(first.observation["flash"] is not second.observation["flash"])
        expected = empty_projection(self.pair)
        checksum = f.digest(expected)
        for inspected in (first, second):
            row, media = self._observe(inspected.observation)
            _require(row == "P3" and type(inspected.projection) is bytes and
                     inspected.projection == expected and inspected.digest == checksum)
        for path, inspected in zip(self._paths(), (first,second)):
            with path.open("x+b",buffering=0) as dest:
                _append(dest, inspected.projection)
        challenge, session = secrets.token_bytes(32), secrets.token_bytes(32)
        _require(j.attempt < 2**64-1 and len(challenge) == len(session) == 32)
        j = replace(j, attempt=j.attempt+1, challenge=challenge)
        params = pack("<Q32s6s24sQ32sBQ", grant.trial, session, j.board,
                      grant.instance, 1, checksum, grant.mode, grant.boot)
        packet = (_event(j, self.pair, working) + _frame(j,"start-v1",media,self.pair,"P3")
                  + j.manifest + params)
        self._commit(b"L", packet)
        self._archive()
        self._live = True

    def _apply(self, tag, payload):
        j = self.checkpoint
        if tag == b"L":
            _require(j.phase == "P3" and not j.issued and not self._next and len(payload) == 535)
            attempt = unpack_from("<Q",payload,16)[0]
            challenge, session = payload[24:56], payload[424:456]
            _require(attempt == j.attempt+1 and challenge != session and
                     challenge not in self._used and session not in self._used)
            j = replace(j, attempt=attempt, challenge=challenge, issued=True)
            release = _event(j,self.pair,f.digest(self.images[1]))
            _require(payload[:128] == release and payload[384:416] == j.manifest)
            _require(payload[128:384] == _frame(j,"start-v1",payload[296:328],self.pair,"P3"))
            self._params = payload[416:]
            _require(self._params[:8] != bytes(8) and self._params[40:78] ==
                     j.board+self.pair[64:88]+pack("<Q",1) and self._params[110:] == pack("<BQ",0,1))
            self.checkpoint = replace(j,release=release)
            self._packet, self._stage, self._last = payload, "request", 0
            return
        if self._stage is None:
            return super()._apply(tag, payload)
        _require(tag == b"W" and len(payload) >= 16)
        elapsed, opened = unpack_from("<QQ",payload)
        message = payload[16:]
        _require(elapsed >= self._last and opened <= 500000 and elapsed >= opened)
        # Absolute upper bound through the last ACK byte, including S1.
        # Check before accepting or replaying any evidence of a successful boot.
        _require(elapsed <= 40_000_000)
        age = elapsed-opened
        self._last = elapsed
        if self._stage == "request":
            _require(message == b"GET-REL\0" and age < 500000)
            self._opened = opened
            self._stage, self._reply = "enter", self._packet
            return
        _require(opened == self._opened and age >= 500000)
        if self._stage in ("enter","base"):
            _require(elapsed <= 5000000 and age <= 4500000)
        if self._stage == "enter":
            _require(message == b"ENTER\0\0\0"+j.release[8:120]+bytes(8))
            self.checkpoint = replace(j, enter=message)
            self._stage, self._reply = "base", b"ACK-ENT\0"+message[8:]
        elif self._stage == "base":
            _require(message == b"BASE-W"+self._params)
            self._stage, self._reply = "register", b"BASE-A"+self._params
        elif self._stage in ("register","enable"):
            # Empty V has no allocation change. Other BASE-C paths are blocked.
            _require(elapsed <= 6000000 and age <= 5500000)
            old, code = (1,1) if self._stage == "register" else (2,3)
            root = registered_root(self.pair)
            _require(message == b"BASE-C"+self._params[:70]+pack("<QQBQ",old,2,code,0)
                     + f.digest(root) + root)
            self.checkpoint = replace(j,registered=True)
            self._stage, self._reply = ("enable" if code == 1 else "ready"), None
        elif self._stage == "ready":
            _require(j.registered and message == b"READY\0\0\0"+j.release[8:])
            self.checkpoint = replace(j,ready=message)
            self._stage, self._reply = "done", b"ACK-RDY\0"+message[8:]
        else:
            raise Stop("closed release")

    def exchange(self, message, elapsed, *, opened=None):
        """Offline elapsed bound in us from commanded boot through ACK completion.

        Supply the upper bound including persistence, transmission and clock
        error. Arrival time alone cannot authorize a live acknowledgement.
        """
        _require(self._live)
        self._live = False
        self._load()
        _require(self._stage and type(message) is bytes and type(elapsed) is int and 0 <= elapsed < 2**64)
        if self._stage == "request":
            _require(type(opened) is int and 0 <= opened <= 500000)
        else:
            _require(opened is None)
            opened = self._opened
        if self._stage in ("register","enable"):
            # Only 133 bytes arrive from W. Append the independently reconstructed
            # empty-volume root to the PC evidence, never to the wire packet.
            _require(len(message) == 133)
            message += registered_root(self.pair)
        if self._stage == "base":
            self._archive()
        self._commit(b"W",pack("<QQ",elapsed,opened)+message)
        self._live = self._stage != "done"
        return self._reply

    def outcome(self):
        """Only return a final row once the attempt has stopped. Never retransmit."""
        self._load()
        _require(self._stage)
        self._archive()
        if self._live:
            return "WAIT"
        return f._released(self.checkpoint,f.digest(self.images[1]),self.pair)
