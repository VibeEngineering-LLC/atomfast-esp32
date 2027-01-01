"""Strict RAM projection receiver and single CP210x handoff, no default authority.

Owner is responsible for the authorized reader digest, pinning reader.start,
read/launch permits, power and custody across port closes, proof of ROM entry,
reset wiring and ability to return to normal boot even after a lost request.
No standard stub or raw flash reads. No physical operations at import time.
"""
from dataclasses import dataclass
from struct import Struct

import f1_install as f
import f1_modes as m
import f1_readback as r
import f1_transport as t
from f1_inspect import History, Edge, Rights, inspect, reconstruct
from f1_journal import _require
from f1_wire import _Wire, now_us, duration


EDGE = Struct("<8sB6s32s32s32s32sBB")
SIZE = 23_337_728


@dataclass(frozen=True)
class Access:
    read: r.Plan
    mode: m.Plan
    history: History
    reader_sha256: bytes


@dataclass(frozen=True)
class Start:
    access: Access
    ticket: bytes


def frames(wire,edge,intact):
    """Drain both before disk I/O. 8N1 at 115200 needs >2025 s per pass."""
    result = []
    for n in (1,2):
        target = EDGE.pack(b"F1EDGE1\0",n,edge.board,edge.working,edge.selected,
                           edge.accepted,f.digest(edge.current),1,1)
        # Ten minutes per pass for RAM startup, media checks and link stalls.
        end = wire.time()+duration(SIZE+2*EDGE.size+32)+600_000_000
        _require(intact() is True and wire.read(EDGE.size,end)==target)
        data = bytearray()
        while len(data)<SIZE:
            data.extend(wire.read(min(65536,SIZE-len(data)),end))
            _require(intact() is True)
        checksum = wire.read(32,end)
        _require(wire.read(EDGE.size,end)==target and intact() is True)
        result.append((bytes(data),checksum))
    _require(wire.stream.in_waiting == 0)
    for data,checksum in result:
        _require(data[:4]==b"F1B1" and checksum==f.digest(data))
    _require(result[0]==result[1])
    return result


class _StartOwner:
    """The consumed plan is Start, never a service-mode permission."""
    def __init__(self,owner,start):
        self.owner,self.start = owner,start

    def custody(self,target):
        return self.owner.custody(target)

    def consume(self,mode,nonce):
        _require(mode==self.start.access.mode and self.owner.read_ticket()==self.start.ticket)
        receipt = self.owner.consume(self.start,nonce)
        _require(type(receipt) is r.Permit and receipt.plan==self.start and receipt.nonce==nonce)
        self.receipt = receipt
        return r.Permit(mode,nonce,receipt.sequence)

    def reread(self,sequence):
        _require(self.owner.read_ticket()==self.start.ticket and sequence==self.receipt.sequence)
        actual = self.owner.reread(sequence)
        _require(type(actual) is r.Permit and actual==self.receipt)
        return r.Permit(actual.plan.access.mode,actual.nonce,actual.sequence)


class _InspectModes(m.Modes):
    def enter_service(self,kit):
        raise ValueError("not service")

    def boot(self,release):
        raise ValueError("not RELEASE")

    def start_inspection(self):
        _require(self.plan.release==b"")
        return self._start()


class _Link:
    def __init__(self,access,owner,edge,passes):
        self.access,self.owner,self.edge,self.passes = access,owner,edge,passes
        self.n = 0
        self.mode = self.ticket = None

    def authorize(self,h):
        _require(h==self.access.history)
        return self.owner.authorize(self.access)

    def intact(self):
        return self.owner.custody(self.access.read.target)

    def survey(self):
        # Both independently checked edge pairs were consumed by frames().
        _require(self.intact() is True and self.mode is None)
        return self.edge

    def read(self,n):
        _require(n==self.n+1 and n<=2 and self.mode is None)
        self.n = n
        return self.passes[n-1]

    def spend(self,ticket):
        _require(self.n==2 and self.ticket is None and self.mode is None)
        self.ticket = ticket
        self.owner.spend(Start(self.access,ticket))

    def reread(self):
        return self.owner.read_ticket()

    def launch(self):
        _require(self.ticket and self.mode is None and self.reread()==self.ticket)
        owner = _StartOwner(self.owner,Start(self.access,self.ticket))
        self.mode = _InspectModes(self.access.mode,owner)
        stream,self.origin = self.mode.start_inspection()
        self.wire = _Wire(stream,now_us)
        _require(0<=self.origin<=self.wire.time())
        return 0  # WireBoot convention, conservative lower bound on opening.

    def receive(self,size,end):
        data = self.wire.read(size,self.origin+end)
        return data,self.wire.time()-self.origin

    def send(self,data,end):
        self.mode._live()
        return self.wire.send(data,self.origin+end)-self.origin


def run(path,access,owner,reader):
    """Prepared, stopped ROM only. Reader is a separately authorized RAM loader."""
    _require(type(access) is Access and f._identifier(access.reader_sha256,32))
    plan,mode,h = access.read,access.mode,access.history
    port = t._validate(plan,None,None)
    _require(m._validate(mode)==port and mode.usb==plan.usb and not mode.release
             and mode.kit.target==plan.target and plan.target.board==h.grant.board)
    _require(reader.sha256==access.reader_sha256 and not path.exists())
    a = h.grant
    edge = Edge(a.board,a.working,a.working,a.working,reconstruct(h).current,True,True)
    _require(owner.authorize(access)==Rights(h,True,True,True,True,True))
    _require(t._EXCLUSIVE.acquire(blocking=False))
    try:
        _require(owner.custody(plan.target) is True)
        r._consume(owner,access)
        with r._rom(port,plan.usb) as (rom,sizes):
            _require(rom.IS_STUB is False and sizes.get(plan.jedec>>16)=="32MB")
            rom.cache.update(usb_vid=0x10c4,usb_pid=0xea60)
            rom.sync()
            _require(rom.sync_stub_detected is False)
            t._guard(rom,sizes,plan,port,owner.custody)
            stream = reader.start(rom,plan)
            _require(stream is rom._port and stream.exclusive is True)
            passes = frames(_Wire(stream,now_us),edge,lambda:owner.custody(plan.target))
            _require(not stream.in_waiting and r._usb_matches(plan.usb,port) is True)
        _require(stream.is_open is False)
        link = _Link(access,owner,edge,passes)
        try:
            result = inspect(path,h,link)
            _require(link.mode.stream.in_waiting==0)
            return result
        finally:
            if link.mode is not None:
                link.mode.close()
    finally:
        t._EXCLUSIVE.release()

