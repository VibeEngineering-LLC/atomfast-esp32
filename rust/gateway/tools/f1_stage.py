"""PC executor for the F02 wired stages. No backend or default authority.

The protected owner supplies an independently validated kit and baseline,
a single exclusive physical session and a separate approval ledger. This
module cannot establish signature validity, electrical safety, backup
provenance, physical identity or owner authority on its own. An interrupted
operation never retries here. Reconcile only once the executor is stopped.
"""
from dataclasses import dataclass, field, replace
import secrets
from typing import Protocol

import f1_install as f
from f1_journal import Store, _command, _frame, _require


@dataclass(frozen=True)
class Target:
    board: bytes
    port: bytes
    protection: bytes
    capacity: int
    custody: bytes  # identifier of the continuous exclusive session


@dataclass(frozen=True)
class Kit:
    target: Target
    number: int
    manifest: bytes
    original: bytes
    approval: bytes  # external evidence digests, not self-issued permits
    recovery: bytes
    signatures: bytes


@dataclass(frozen=True)
class Reading:
    target: Target
    flash: bytes = field(repr=False)
    held: bool
    exclusive: bool
    running: bool
    installation_mode: bool

    def observation(self):
        return dict(board=self.target.board, flash=self.flash, held=self.held,
                    exclusive=self.exclusive, running=self.running)


@dataclass(frozen=True)
class Request:
    kit: Kit
    attempt: int
    challenge: bytes
    journal_head: bytes
    phase: str
    destination: str
    address: int
    length: int
    source: bytes
    result: bytes
    snapshot: bytes
    command: bytes

    @property
    def target(self):
        return self.kit.target


@dataclass(frozen=True)
class ServiceRequest:
    kit: Kit
    phase: str
    journal_head: bytes
    snapshot: bytes
    command: bytes
    # Exact address, size, source SHA-256 and target SHA-256 for each changed object.
    changes: tuple[tuple[int, int, bytes, bytes], ...]
    entry_nonce: bytes


@dataclass(frozen=True)
class Receipt:
    request: Request | ServiceRequest
    sequence: int


class Authority(Protocol):
    def consume(self, request: Request | ServiceRequest) -> Receipt | None:
        """Verify kit, rights and fresh exact owner confirmation, persist use once."""
        ...

    def reread(self, sequence: int) -> Receipt:
        """Independently retrieve the durable receipt from protected storage."""
        ...


class Memory(Protocol):
    def read(self) -> Reading:
        """Fresh complete read under exclusive custody, no cached observations."""
        ...

    def compare_replace(self, request: Request, replacement: bytes) -> None:
        """Recheck custody, mode, stopped service, target and input at dispatch.

        Fail closed on change. Apply exactly the authorized range once, keeping
        reset held. No retry, extra erase, implicit reset or boot on exit.
        """
        ...


def _validate(store, kit, original):
    store._load()
    j = store.checkpoint
    _require(type(kit) is Kit and type(kit.target) is Target and not j.release)
    target = kit.target
    _require(type(target.board) is bytes and target.board == j.board
             and type(target.capacity) is int and target.capacity == f.SIZE
             and type(target.port) is bytes and target.port
             and type(target.protection) is bytes and target.protection)
    _require(type(kit.number) is int and kit.number == j.number)
    for value in (target.custody, kit.approval, kit.recovery, kit.signatures,
                  kit.manifest, kit.original):
        _require(f._identifier(value, 32))
    _require(kit.manifest == j.manifest and kit.original == f.BLANK_HASH
             and type(original) is bytes and len(original) == target.capacity
             and f.digest(original) == kit.original)
    _require(f.inventory(j.number, j.board, store.images) == store.manifest)
    _require(j.phase in (*f.PREFIX, *f.PAIR, *f.PAIR.values(), "S3", "S4", "P1", "P2"))


def _read(memory, kit):
    state = memory.read()
    _require(type(state) is Reading and type(state.target) is Target
             and state.target == kit.target and state.held is True
             and state.exclusive is True and state.running is False
             and state.installation_mode is True and type(state.flash) is bytes
             and len(state.flash) == f.SIZE)
    return state.observation()


def _change(store):
    row = store.checkpoint.phase
    if row in f.PREFIX[:-1]:
        i = f.PREFIX.index(row)
        return f.LAYOUT[i][0], store.images[i], f.PREFIX[i+1]
    if row == "P1":
        addr, length = f.LAYOUT[2]
        return addr, b"\xff"*length, "P2"
    _require(row == "P2")
    addr, length = f.LAYOUT[5]
    return addr, store.images[5].ljust(length, b"\xff"), "P3"


def reconcile(store: Store, memory: Memory, kit: Kit, original: bytes) -> str:
    """Reconcile an interrupted stage by fresh readback only, without issuing it."""
    _validate(store, kit, original)
    return store.settle(_read(memory, kit))


def execute(store: Store, memory: Memory, authority: Authority, kit: Kit,
            original: bytes) -> str:
    """Perform one P0.k, P1 or P2 transition. Any exception stops the sequence."""
    _validate(store, kit, original)
    _require(store.checkpoint.phase in (*f.PREFIX[:-1], "P1", "P2"))
    _require(authority is not memory and store._next is None)
    before = _read(memory, kit)
    address, replacement, destination = _change(store)
    size = len(replacement)
    source = before["flash"][address:address+size]
    _require(len(source) == size and source != replacement)
    store.reserve(before, secrets.token_bytes(32))
    try:
        j = store.checkpoint
        name = _command(j.phase)
        frame = _frame(j, name, store._media, store.pair, j.phase)
        request = Request(kit, j.attempt, j.challenge, store._head, j.phase,
                          destination, address, size, f.digest(source),
                          f.digest(replacement), f.digest(before["flash"]), frame)
        _approve(authority,request)
        # Never carry approval across a changed input, even if the command
        # addresses only a subset of the independently checked flash.
        current = _read(memory, kit)
        _require(current == before and store._head == request.journal_head)
        _require(store.issue(current) == frame)
        memory.compare_replace(request, replacement)
        after = _read(memory, kit)
        row, media = store._observe(after)
        _require(row == destination and after["flash"][address:address+size] == replacement)
        response = _frame(j, name, media, store.pair, row, response=True)
        return store.settle(after, reply=response)
    finally:
        store._live = False

class Service(Protocol):
    """Exclusive ROM → service → ROM handoff. No automatic retries."""
    def start(self, kit: Kit) -> bytes:
        """Enter the checked service image and return one complete hello-v1."""
        ...

    def exchange(self, packet: bytes) -> bytes:
        """Bounded single transmission, returning exactly one complete reply."""
        ...

    def stop(self) -> Target:
        """Confirm stopped service, restored holding and sole ROM ownership."""
        ...


def _approve(authority, request):
    receipt = authority.consume(request)
    _require(type(receipt) is Receipt and type(receipt.sequence) is int
             and 0 < receipt.sequence < 2**64 and receipt.request == request)
    saved = authority.reread(receipt.sequence)
    _require(type(saved) is Receipt and saved == receipt)


def _hello(store, row, media, incoming):
    _require(type(incoming) is bytes and len(incoming) == 256)
    nonce = incoming[32:64]
    _require(f._identifier(nonce,32))
    blank = replace(store.checkpoint, number=0, attempt=0, challenge=nonce, manifest=bytes(32))
    expected = bytearray(_frame(blank,"hello-v1",media,store.pair,row,True))
    for i in range(2):
        if not expected[70] & (1<<i):
            expected[104+32*i:136+32*i] = bytes(32)
    _require(incoming == expected)
    return nonce


def _objects(store, flash):
    row = store.checkpoint.phase
    edits = []
    if row in f.PAIR.values():
        if row == "S1":
            edits.append((f.PROTECTED+70*f.PAGE,store.pair[:f.PAGE]))
        if row != "S2.3":
            edits.append((f.PROTECTED+102*f.PAGE,store.pair[f.PAGE:]))
        edits.append((f.PROTECTED+2*f.PAGE,f.root(store.pair)))
    elif row == "S3":
        edits.append((0x10000,f.selection(f.digest(store.images[1]))))
    elif row == "S4":
        edits.append((0x23000,f.acceptance(f.digest(store.images[1]))))
    return tuple((at,len(blob),f.digest(flash[at:at+len(blob)]),f.digest(blob))
                 for at,blob in edits)


def service_step(store: Store, memory: Memory, service: Service, authority: Authority,
                 kit: Kit, original: bytes) -> str:
    """One S0, Q+S1/S2, S3 or S4. ROM is never read while service owns the link."""
    _validate(store,kit,original)
    _require(store._next is None and authority is not memory and authority is not service)
    _require(store.checkpoint.phase in ("S0", *f.PAIR, "S3", "S4"))
    before = _read(memory,kit)
    row,media = store._observe(before)
    snapshot = f.digest(before["flash"])
    entry_nonce = secrets.token_bytes(32)
    _approve(authority,ServiceRequest(kit,"enter-service",store._head,snapshot,b"",(),entry_nonce))
    # Only immutable independent pre-entry data is used while the service runs.
    # The live executor checks local state again before each mutation.
    try:
        incoming = service.start(kit)
        nonce = _hello(store,row,media,incoming)
        store.reserve(before,nonce)
        bind = store.issue(before)
        _require(bind.startswith(b"bind-v1\0"))
        store.confirm(before,service.exchange(bind))
        for _ in range(2):  # Q+S is the only two-command continuation.
            j = store.checkpoint
            header = _frame(j,_command(j.phase),media,store.pair,row)
            packet = header + (store.pair if j.phase in f.PAIR else b"")
            request = ServiceRequest(kit,j.phase,store._head,snapshot,header,
                                     _objects(store,before["flash"]),entry_nonce)
            _approve(authority,request)
            _require(store._head == request.journal_head and store.issue(before) == packet)
            reply = service.exchange(packet)
            if j.phase in f.PAIR:
                store.confirm(before,reply)
                continue
            if j.phase == "S0":
                store.save_plan(reply)
                reply = b""
            else:
                _require(type(reply) is bytes and len(reply) == 256 and reply[200] == 0)
            break
        else:
            raise AssertionError("invalid service sequence")
    except BaseException:
        store._live = False
        raise
    finally:
        try:
            target = service.stop()
            _require(type(target) is Target and target == kit.target)
        except BaseException:
            store._live = False
            raise
    # Until this succeeds _next remains occupied. Only reconcile may close
    # the attempt after a lost command or uncertain exit.
    try:
        return store.settle(_read(memory,kit),reply=reply)
    finally:
        store._live = False
