"""Independent short-range receiver evidence, observer08 F1O1 v1.

Project format only, no manufacturer interface. The adapter must authenticate
the authorized open pair, preserve physical transmission and retransmission
evidence separately and attest each exact event via proof(number,event).
Provide Health from an independent continuous receiver status channel,
including intervals with no transmissions. Preserve Seal separately with the
attempt metadata. Neither a file digest nor an idle BLE source proves health.
"""
from collections import OrderedDict
from dataclasses import dataclass
from hashlib import sha256
from math import isfinite
from pathlib import Path
from struct import pack, pack_into, unpack_from

from f1_journal import Stop, _append


def _require(ok):
    if not ok:
        raise Stop("F1O1 independent input conflict")


def _uint(n):
    return type(n) is int and 0 <= n < 2**64


@dataclass(frozen=True)
class Values:
    flags: int
    dose: float
    rate: float
    pulses: int
    cps: float
    battery: int | None
    temperature: int
    mask: int
    fields: bytes


def decode(data):
    """Plus2 field map, design §1 and M1 boundary. No gateway decoder."""
    _require(type(data) is bytes)
    if len(data) != 13:
        return None
    flags,dose,rate,pulses,battery,temp = unpack_from("<BffHbb",data)
    if not isfinite(dose) or dose < 0 or not 0 <= rate <= 1000:
        return None
    valid = 0 <= battery <= 100
    fields = pack("<BffHbb",flags,dose,rate,pulses,battery,temp)
    _require(fields == data)
    return Values(flags,dose,rate,pulses,pulses/2,battery if valid else None,
                  temp,127 if valid else 95,fields)


@dataclass(frozen=True)
class Event:
    connection: int
    source: int
    stamp: int
    transmission: int
    low: int
    high: int
    payload: bytes
    kind: int = 1
    ref: int = 0
    losses: int = 0


@dataclass(frozen=True)
class Scope:
    trial: int
    boot: int
    routes: tuple
    start: int
    end: int
    reserve_cells: int

    @property
    def cells(self):
        return ((self.end-self.start+999999)//1000000)*12+self.reserve_cells


@dataclass(frozen=True)
class Seal:
    scope: Scope
    raw: bool
    cells: int
    events: int
    sha256: bytes


@dataclass(frozen=True)
class Pulse:
    time: int
    sequence: int
    events: int  # cumulative adapter output, including repeat and marker
    healthy: bool = True


@dataclass(frozen=True)
class Health:
    max_interval: int
    pulses: tuple[Pulse,...]


def _cells(scope,e,n,first,raw):
    data = e.payload
    prefix = bytearray(64)
    pack_into("<H3Q",prefix,0,len(data),e.stamp,e.transmission,e.losses)
    prefix[62] = e.kind
    if len(data)==13:
        prefix[28:41] = data
    reading = None if raw or e.kind not in (1,2) else decode(data)
    if reading is not None:
        pack_into("<H",prefix,26,reading.mask)
        pack_into("<13sd",prefix,41,reading.fields,reading.cps)
    result = 3 if e.kind in (3,4) else 0
    body = prefix+data
    out = bytearray()
    for i in range(0,len(body),896):
        part = body[i:i+896]
        cell = bytearray(1024)
        pack_into("<4sBBH11Q",cell,0,b"F1O1",1,result,len(part),scope.trial,first+i//896,
                  scope.boot,e.connection,e.source,n,e.low,e.high,0,0,e.ref)
        cell[128:128+len(part)] = part
        cell[96:128] = sha256(cell[:96]+cell[128:]).digest()
        out.extend(cell)
    return bytes(out)


class _Trace:
    def __init__(self,scope,raw):
        from f1_events import Route
        _require(type(scope) is Scope and type(raw) is bool)
        _require(all(_uint(v) for v in (scope.trial,scope.boot,scope.start,scope.end,
                                        scope.reserve_cells,scope.cells)))
        _require(scope.trial and scope.boot and scope.start < scope.end)
        _require(type(scope.routes) is tuple and scope.routes)
        self.routes = {}
        for r in scope.routes:
            _require(type(r) is Route and all(_uint(v) and v for v in vars(r).values()))
            _require(r.device < 2**48 and r.stream < 2**32 and r.connection not in self.routes)
            self.routes[r.connection] = r
        self.raw,self.scope = raw,scope
        self.cells = self.count = self.connection = self.stamp = self.losses = self.transmission = 0
        self.time = scope.start
        self.hash = sha256()
        self.first = OrderedDict()

    def encode(self,e):
        _require(type(e) is Event and type(e.payload) is bytes and len(e.payload)<65536)
        _require(all(_uint(v) for v in (e.connection,e.source,e.stamp,e.transmission,e.low,
                                        e.high,e.kind,e.ref,e.losses,self.count+1)))
        _require(e.kind in (1,2,3,4) and self.time<=e.low<=e.high<=self.scope.end)
        _require(e.connection in self.routes and self.routes[e.connection].source==e.source)
        if e.connection!=self.connection:
            _require(e.connection>self.connection)
            self.connection = e.connection
            self.transmission = self.stamp = self.losses = 0
            self.first.clear()
        _require((e.kind==2)==bool(e.ref))
        if e.kind==3:
            _require(not e.payload and e.losses>self.losses)
        else:
            _require(e.losses==self.losses)
        if e.kind in (1,2):
            _require(e.transmission>0)
        if e.transmission:
            _require(not self.transmission or e.transmission==self.transmission+1)
            self.transmission = e.transmission
        if e.kind==3 and self.transmission:
            self.transmission += e.losses-self.losses-int(bool(e.transmission))
            _require(_uint(self.transmission))
        if e.stamp or e.kind in (1,2):
            _require(e.stamp>=self.stamp)
            self.stamp = e.stamp
        if e.kind==2:
            _require(self.first.get(e.ref)==(len(e.payload),sha256(e.payload).digest()))
        if e.kind==1:
            self.first[self.count+1] = len(e.payload),sha256(e.payload).digest()
            if len(self.first)>4096:
                self.first.popitem(last=False)
        self.losses,self.time = e.losses,e.low
        record = _cells(self.scope,e,self.count+1,self.cells+1,self.raw)
        self.cells += len(record)//1024
        _require(self.cells<=self.scope.cells)
        self.count += 1
        self.hash.update(record)
        return record

    def seal(self):
        return Seal(self.scope,self.raw,self.cells,self.count,self.hash.digest())


class Writer:
    """Fresh path per attempt. A failed witness or torn write poisons the handle."""
    def __init__(self,path,scope,proof,*,raw=False):
        _require(callable(proof))
        self.path,self.proof = Path(path),proof
        self.trace = _Trace(scope,raw)
        self.active,self.seal = False,None

    def __enter__(self):
        _require(not hasattr(self,"file"))
        self.file = self.path.open("x+b",buffering=0)
        self.active = True
        return self

    def add(self,event):
        _require(self.active)
        self.active = False
        record = self.trace.encode(event)
        _require(self.proof(self.trace.count,event) is True)
        _append(self.file,record)
        self.active = True
        return self.trace.count

    def __exit__(self,kind,*exc):
        live,self.active = self.active,False
        self.file.close()
        if live and kind is None:
            self.seal = self.trace.seal()


def read(path,scope,seal):
    """Verify canonical cells, continuation, links and independent end witness.

    Records are provisional until this iterator has reached its verified end.
    """
    _require(type(seal) is Seal and seal.scope == scope)
    trace = _Trace(scope,seal.raw)
    _require(_uint(seal.cells) and _uint(seal.events) and seal.cells<=scope.cells)
    with Path(path).open("rb") as file:
        while trace.cells<seal.cells:
            cell = file.read(1024)
            _require(len(cell)==1024)
            length,stamp,tx,losses = unpack_from("<H3Q",cell,128)
            more = (length+63)//896
            _require(trace.cells+1+more<=seal.cells)
            record = cell+file.read(more*1024)
            _require(len(record)==(1+more)*1024)
            payload = (cell[192:]+b"".join(record[i+128:i+1024]
                                            for i in range(1024,len(record),1024)))[:length]
            conn,src,_,low,high,_,_,ref = unpack_from("<8Q",cell,32)
            e = Event(conn,src,stamp,tx,low,high,payload,cell[190],ref,losses)
            _require(trace.encode(e)==record)
            yield e
        _require(not file.read(1) and trace.seal()==seal)


def observations(path,scope,seal,health):
    """Short trace bridge. No credit across any lost or ambiguous observation."""
    from f1_events import Observed
    _require(type(health) is Health and _uint(health.max_interval) and health.max_interval)
    pulses = health.pulses
    _require(type(pulses) is tuple and len(pulses)>=2)
    prev = None
    for p in pulses:
        _require(type(p) is Pulse and p.healthy is True and all(
            _uint(v) for v in (p.time,p.sequence,p.events)))
        if prev is not None:
            _require(0<p.time-prev.time<=health.max_interval and p.sequence==prev.sequence+1
                     and p.events>=prev.events)
        prev = p
    _require(pulses[0].time==scope.start and pulses[0].events==0
             and pulses[-1].time==scope.end and pulses[-1].events==seal.events)
    routes = {r.connection:r for r in scope.routes}
    out = []
    k = 1
    for n,e in enumerate(read(path,scope,seal),1):
        while pulses[k].events<n:
            k += 1
        _require(e.high>=pulses[k-1].time and e.low<=pulses[k].time)
        _require(e.kind in (1,2))
        if e.kind==1:
            _require(len(out)<4096 and len(e.payload)<=344)
            out.append(Observed(n,e.payload,routes[e.connection]))
    return tuple(out)
