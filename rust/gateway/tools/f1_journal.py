"""Offline F02 evidence log. One locked writer, separate protected anchor.

The owner supplies a trusted directory for the anchor, independent of the
journal, that cannot be replaced, deleted or rolled back by the journal
writer's adversary. The paths must be stable, private, local files. Hashes
alone cannot protect a simultaneous rollback of both stores. Never recreate
a missing store for a known board. No automatic repair of incomplete tails.

Only the current context owns a live attempt. On reopen, reconcile against a
fresh independent observation before reserving again. The generated frames
are evidence for the PC model, never permission to send them. P3 remains
blocked until the external survey and RELEASE protocol are implemented.
"""
from contextlib import ExitStack
from dataclasses import replace
from hashlib import sha256
import os
from pathlib import Path
from struct import pack, unpack_from

import f1_install as f


class Stop(ValueError):
    """Uncertain or inadmissible evidence. Do not execute a command."""


def _require(condition):
    if not condition:
        raise Stop("F02 evidence conflict")


def _lock(fd):
    if os.name == "nt":
        import msvcrt
        msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)


def _append(file, data):
    file.seek(0, os.SEEK_END)
    _require(file.write(data) == len(data))
    file.flush()
    os.fsync(file.fileno())
    file.seek(-len(data), os.SEEK_END)
    _require(file.read() == data)


def _media(flash):
    result = sha256()
    for start, end in ((19, 35), (38, 64), (2624, 8192)):
        result.update(memoryview(flash)[start*f.PAGE:end*f.PAGE])
    return result.digest()


def _fields(row):
    if row in f.PREFIX:
        return 0, f.PREFIX.index(row), 0, 0, 0
    if row in f.PAIR:
        mask = int(row[-1])
        return mask, 5, (0, 1, 3).index(mask), 0, 0
    _require(row in f.TAIL)
    return 3, 5, 3, int(row != "S3"), int(row.startswith("P"))


def _command(row):
    if row.startswith("P0."):
        return "stage-v1"
    if row in f.PAIR:
        return "pair-v1"
    return {"S0":"plan-v1", "S1":"create-v1", "S2.1":"resume-v1", "S2.3":"resume-v1",
            "S3":"select-v1", "S4":"accept-v1", "P1":"retire-v1", "P2":"loader-v1"}[row]


def _frame(j, name, media, pair, row, response=False):
    mask, k, volume, selected, accepted = _fields(row)
    hashes = bytes(64) if pair is None else f.digest(pair[:4096])+f.digest(pair[4096:])
    prefix = int(j.phase[-1]) if name == "stage-v1" else 0
    body = pack("<16sQQ32s6sBB32s64s32s", name.encode("ascii"), j.number, j.attempt,
                j.challenge, j.board, mask, prefix, j.manifest, hashes, media)
    tail = bytes((0, k, volume, selected, accepted)) if response else b""
    return body + tail.ljust(56, b"\0")


class Store:
    """Append-only evidence for one installation. Use as a context manager."""

    def __init__(self, data, anchor, manifest, images, *, create=False):
        self.paths = Path(data), Path(anchor)
        _require(type(manifest) is bytes and len(manifest) == 302)
        number, board = unpack_from("<Q6s", manifest, 8)
        _require(type(create) is bool and f.inventory(number, board, images) == manifest)
        self.manifest, self.images = manifest, images
        self.initial = f.Journal(number, board, f.digest(manifest), "P0.0", None)
        self.create = create
        self._stack = ExitStack()
        self._live = False
        self._usable = False

    def __enter__(self):
        mode = "x+b" if self.create else "r+b"
        with ExitStack() as stack:
            _require(not hasattr(self, "_anchor"))
            self._anchor = stack.enter_context(self.paths[1].open(mode, buffering=0))
            _lock(self._anchor.fileno())
            self._data = stack.enter_context(self.paths[0].open(mode, buffering=0))
            _require(not self.paths[0].samefile(self.paths[1]))
            self._usable = True
            if self.create:
                self._commit(b"H", self.manifest, initial=True)
            else:
                self._load()
            self._stack = stack.pop_all()
        return self

    def __exit__(self, *exc):
        self._usable = self._live = False
        self._stack.close()

    def _load(self):
        _require(self._usable)
        self._usable = False
        for path, stream in zip(self.paths, (self._data, self._anchor)):
            _require(os.path.samestat(path.stat(), os.fstat(stream.fileno())))
            stream.seek(0)
        self._head = bytes(32)
        self._used = set()
        self.checkpoint = self.initial
        self.pair = self._pending = self._next = None
        count = 0
        while header := self._data.read(5):
            _require(len(header) == 5)
            size = int.from_bytes(header[1:], "little")
            _require(0 < size <= 8500)
            payload = self._data.read(size)
            _require(len(payload) == size)
            self._head = f.digest(self._head + header + payload)
            _require(self._anchor.read(32) == self._head)
            if count == 0:
                _require(header[:1] == b"H" and payload == self.manifest)
            else:
                self._apply(header[:1], payload)
            count += 1
        _require(count and not self._anchor.read(1))
        self._usable = True

    def _commit(self, tag, payload, *, initial=False):
        _require(self._usable)
        if initial:
            self._head = bytes(32)
        else:
            before = self._head
            self._load()
            _require(self._head == before)
            self._apply(tag, payload)
        self._usable = False
        record = tag + pack("<I", len(payload)) + payload
        expected = f.digest(self._head + record)
        _append(self._data, record)
        _append(self._anchor, expected)
        self._usable = True
        self._load()
        _require(self._head == expected)

    def _apply(self, tag, payload):
        j = self.checkpoint
        if tag == b"R":
            _require(self._next is None and len(payload) == 72 and j.phase != "P3")
            attempt, challenge, self._media = unpack_from("<Q32s32s", payload)
            _require(attempt == j.attempt+1 and challenge not in self._used)
            self._used.add(challenge)
            self.checkpoint = replace(j, attempt=attempt, challenge=challenge)
            self._next = "bind-v1" if j.phase.startswith(("Q", "S")) else _command(j.phase)
            return
        _require(self._next is not None)
        if tag == b"I":
            _require(self._pending is None and not j.issued)
            _require(payload == _frame(j, self._next, self._media, self.pair, self._origin))
            self._pending = self._next
            if self._next != "bind-v1":
                self.checkpoint = replace(j, issued=True)
        elif tag == b"C":
            _require(self._pending in ("bind-v1", "pair-v1"))
            _require(payload == _frame(j, self._pending, self._media, self.pair, j.phase, True))
            if self._pending == "pair-v1":
                self.checkpoint = replace(j, phase=f.PAIR[j.phase], issued=False)
            self._next = _command(self.checkpoint.phase)
            self._pending = None
        elif tag == b"V":
            # Authenticated plan received, but ROM has not yet verified no change.
            _require(self._pending == "plan-v1" and j.issued and self.pair is None)
            pages = self._check_plan(payload)
            _require(payload[:256] == _frame(j,"plan-v1",self._media,pages,"Q0",True))
            self.pair = pages
            self.checkpoint = replace(j,plan=f.digest(pages))
        elif tag == b"F":
            _require(len(payload) >= 40)
            row = payload[:8].rstrip(b"\0").decode("ascii")
            media, reply = payload[8:40], payload[40:]
            _require(row in f._boundaries(j))
            if self._pending == "plan-v1":
                _require(media == self._media)
                if self.pair is None:
                    self.pair = self._check_plan(reply)
                else:
                    _require(not reply and j.plan == f.digest(self.pair))
            if reply:
                _require(self._pending and reply[:256] == _frame(j, self._pending, media, self.pair, row, True))
                if self._pending != "plan-v1":
                    _require(len(reply) == 256 and row == f._boundaries(j)[-1])
            self.checkpoint = replace(j, phase=row, issued=False,
                                      plan=f.digest(self.pair) if self.pair else None)
            self._pending = self._next = None
        else:
            raise Stop("unknown record")

    @property
    def _origin(self):
        row = self.checkpoint.phase
        return next((q for q, s in f.PAIR.items() if row == s), row)

    def _observe(self, observation, *, pair=None):
        _require(type(observation) is dict and set(observation) ==
                 {"board", "flash", "held", "exclusive", "running"})
        observed = f.recover(self.checkpoint, manifest=self.manifest, images=self.images,
                             pair=self.pair if pair is None else pair, **observation)
        _require(observed in (*f.PREFIX, *f.PAIR, *f.TAIL))
        return observed, _media(observation["flash"])

    def reserve(self, observation, challenge):
        self._load()
        _require(self._next is None and type(challenge) is bytes and len(challenge) == 32)
        row, media = self._observe(observation)
        _require(row == self.checkpoint.phase and self.checkpoint.attempt < 2**64-1)
        self._commit(b"R", pack("<Q", self.checkpoint.attempt+1)+challenge+media)
        self._live = True

    def issue(self, observation):
        self._load()
        _require(self._live and self._next is not None and not self._pending)
        self._live = False
        row, media = self._observe(observation)
        _require(row == self._origin and media == self._media)
        request = _frame(self.checkpoint, self._next, media, self.pair, row)
        self._commit(b"I", request)
        self._live = True
        return request + (self.pair if self._pending == "pair-v1" else b"")

    def confirm(self, observation, reply):
        self._load()
        _require(self._live and type(reply) is bytes)
        self._live = False
        row, media = self._observe(observation)
        _require(row == self._origin and media == self._media)
        self._commit(b"C", reply)
        self._live = True

    def _check_plan(self, reply):
        _require(len(reply) == 8448)
        pages = reply[256:]
        _require(pages == f.identity(self.checkpoint.board, pages[64:88],
                                     pages[192:216], pages[168:184]))
        return pages

    def save_plan(self, reply):
        """Save in the live service session, before leaving it for ROM readback."""
        self._load()
        _require(self._live and type(reply) is bytes and self._pending == "plan-v1")
        self._commit(b"V", reply)
        self._live = False

    def settle(self, observation, *, reply=b""):
        """Resolve a stopped attempt, including lost reply. Never resume its challenge."""
        self._load()
        live = self._live
        self._live = False
        _require(self._next and type(reply) is bytes and (live or not reply))
        pages = None
        if self._pending == "plan-v1" and self.pair is None:
            _require(len(reply) == 8448)
            pages = reply[256:]
            self.checkpoint = replace(self.checkpoint, plan=f.digest(pages))
        row, media = self._observe(observation, pair=pages)
        self._commit(b"F", row.encode("ascii").ljust(8,b"\0")+media+reply)
        return row
