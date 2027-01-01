"""Registered F1B1, one GET-OBS. No serial, reset or permission provider.

Trusted owner supplies authenticated History (never derived from the passes),
continuous exclusive custody and two fresh read-only projections while held.
authorize verifies prior completion, permissions and fallback including reset.
spend atomically rejects a used trial/session and durably records the full
ticket in an independent protected journal. reread must read that journal.
The timed adapter reports exact elapsed microseconds from launch including
window opening and complete transfers, enforces deadlines *before* sending,
detects resets, extra bytes and errors. No retries, including after failure.
"""
from dataclasses import dataclass
from itertools import chain
import secrets
from struct import pack, pack_into

import f1_install as f
import f1_events
from f1_start import Grant, empty_projection
from f1_journal import _append, _require


@dataclass(frozen=True)
class Raw:
    device: int
    selection: int
    connection: int
    source: int
    config: int
    dictionary: int
    revision: int
    time_us: int
    payload: bytes
    boot: int = 1
    interval_us: int = 0


@dataclass(frozen=True)
class ApFixture:
    """Owner-verified dedicated one-hour AP stand and prior saved pairing."""
    generation: int
    selected: int
    device: int
    evidence: bytes


@dataclass(frozen=True)
class History:
    grant: Grant
    pair: bytes
    boot: int
    settings: tuple  # (generation, selection revision) for A and B
    raw: Raw | tuple[Raw,...] | None  # complete append-only history
    ap: ApFixture | None = None


@dataclass(frozen=True)
class Rights:
    history: History
    stopped_read: bool
    exclusive: bool
    observation: bool
    ordinary_write_on_loss_or_reset: bool
    prior_closed_no_pending: bool


@dataclass(frozen=True)
class Edge:
    board: bytes
    working: bytes
    selected: bytes
    accepted: bytes
    current: bytes
    s1_verified: bool
    settled: bool


@dataclass(frozen=True)
class Plan:
    generation: int
    image: bytes
    current: bytes
    next_root: bytes
    baseline: f1_events.Baseline | None


@dataclass(frozen=True)
class Result:
    grant: Grant
    generation: int
    session: bytes
    baseline: f1_events.Baseline | None


def _at(page):
    index = page-19 if page < 35 else page-38+16 if page < 64 else page-2624+42
    return 128+4160*index


def _block(image,page,state,bank,generation,body,occupied=0,active=0):
    at = _at(page)
    pack_into("<IBBBxQQQQ",image,at,page,state,1,bank,generation,0,occupied,active)
    image[at+64:at+4160] = body


REG = 64+1432
CAT = REG+848


def _records(h):
    if h.raw is None:
        return ()
    rows = h.raw if type(h.raw) is tuple else (h.raw,)
    _require(0 < len(rows) <= 97965)
    return rows


def _source(a,key,index,stream):
    device,src,config,dictionary,revision = key
    source = bytearray(184)
    pack_into("<QQ",source,0,dictionary,config)
    pack_into("<QQ",source,40,src,revision)
    pack_into("<II",source,120,index,1)
    pack_into("<5Q",source,128,*key)
    source[168:] = b"\1"+a.board+b"\1"+device.to_bytes(6,"big")+bytes([int(stream==1)])*2
    return bytes(source)


def _insert(h,image,root):
    """Replay one insertion and restore per RAW. No inferred gaps or repairs."""
    rows,a = _records(h),h.grant
    catalog,streams,statuses = {},{},{}
    seq = {}
    session = 0
    prev = None
    for n,r in enumerate(rows,1):
        _require(type(r) is Raw and type(r.payload) is bytes and not f1_events._decode(r.payload))
        key = (r.device,r.source,r.config,r.dictionary,r.revision)
        _require(all(type(i) is int and 0 < i < 2**64 for i in (*key,r.selection,r.connection,r.boot)))
        _require(r.device < 2**48 and type(r.time_us) is int and 0 <= r.time_us < 2**64)
        _require(r.boot<h.boot and r.config <= max(row[0] for row in h.settings))
        same = False
        if prev:
            _require(r.boot>=prev.boot)
            if prev.boot==r.boot:
                _require(r.connection>=prev.connection and r.time_us>=prev.time_us)
                same = r.connection==prev.connection
                if same:
                    _require((r.selection,r.device)==(prev.selection,prev.device))
        if not same:
            session += 1
        _require(type(r.interval_us) is int and r.interval_us in (0,r.time_us-prev.time_us if same else 0))
        prev = r
        g = r.boot+2*n
        if key not in catalog:
            _require(len(catalog)<64)
            for old in catalog:
                _require((r.device==old[0])==(r.source==old[1]) and r.dictionary!=old[3])
            catalog[key] = (len(catalog)+1,g)
        index = catalog[key][0]
        stream = streams.setdefault(r.source,1 if index==1 else 0x80000000|index)
        seq[stream] = seq.get(stream,0)+1
        logical,slot = divmod(n-1,21)
        if slot==0:
            page = bytearray(4096)
            pack_into("<4sH",page,0,b"AFM1",1)
            pack_into("<Q",page,32,logical)
        at = 64+192*slot
        pack_into("<24sB3xIII4Q",page,at,a.instance,1,index,stream,1,seq[stream],n,r.boot,r.time_us)
        pack_into("<Q5xBH13s3xQQQ",page,at+80,r.config,1,64,r.payload,session,r.source,r.interval_us)
        if slot==20 or n==len(rows):
            pack_into("<QHH",page,48,g,slot+1,192)
            page = f._seal(page)
            mask = (1<<(slot+1))-1
            _block(image,3008+logical,1,0,g,page,mask,mask)
        group,word = divmod(n-1,1008)
        spare = 242+8*root[70]
        root[144+group],root[spare] = root[spare],root[144+group]
        root[70] ^= 1
        statuses[root[144+group]] = group,word+1,g
    _block(image,38,3,0,g,page,mask)
    pack_into("<H",root,6,logical+1)
    pack_into("<H4s",root,40,logical,page[60:64])
    for address,(group,count,gen) in statuses.items():
        status = bytearray(4096)
        pack_into("<4sBB2x24sQ",status,0,b"M1SW",1,group,a.instance,gen)
        status[64:64+4*count] = pack("<I",9)*count
        status = f._seal(status)
        active = root[144+group]==address
        _block(image,7805+address+10*(address>=98),1 if active else 2,0,gen,status)
        if active:
            pack_into("<Q4s",root,272+12*group,gen,status[60:64])
    root[REG+5] = len(seq)
    pack_into("<QQ",root,REG+40,n,session)
    for i,(stream,total) in enumerate(seq.items()):
        pack_into("<IQ",root,REG+80+12*i,stream,total)
    entries = list(catalog)
    for count in range(max(1,len(entries)-1),len(entries)+1):
        bank = count%2
        gen = catalog[entries[count-1]][1]
        data = bytearray(4096)
        pack_into("<4sBBBx24sQ",data,0,b"M1SC",1,bank,count,a.instance,gen)
        for i,item in enumerate(entries[:count]):
            pack_into("<IB3x5Q",data,128+48*i,i+1,1,*item)
        active = count==len(entries)
        if active:
            pack_into("<BBxQ4s",root,CAT+5,bank,count,gen,f._crc(data))
        for i in range(count):
            data[136+48*i:144+48*i] = bytes(8)
        bits = (1<<count)-1
        _block(image,7741+32*bank,1 if active else 2,bank+1,gen,data,bits,bits if active else 0)
    sources = {i:_source(a,item,i,streams[item[1]]) for item,(i,_) in catalog.items()}
    if n==1:
        return f1_events.Baseline(1,page,sources[1],None)
    pages = tuple(bytes(image[_at(3008+i)+64:_at(3008+i)+4160]) for i in range(logical+1))
    return f1_events.Baseline(n,pages,sources,None)


def reconstruct(h):
    """Independent byte-for-byte reconstruction from the owner's prior ledger."""
    a = h.grant
    _require(type(h) is History and type(a) is Grant and type(h.pair) is bytes)
    _require(type(a.trial) is int and 0 < a.trial < 2**64 and type(a.mode) is int and a.mode in (0,1))
    _require(type(h.boot) is int and 0 < h.boot and type(a.boot) is int and a.boot == h.boot+1)
    _require(f._identifier(a.working,32) and h.pair == f.identity(a.board,a.instance,h.pair[192:216],h.pair[168:184]))
    _require(type(h.settings) is tuple and len(h.settings)==2)
    for row in h.settings:
        _require(type(row) is tuple and len(row)==2 and all(type(v) is int and 0 <= v < 2**64 for v in row))
        _require(row[0] or not row[1])
    left,right = (row[0] for row in h.settings)
    _require(left == right == 0 or left%2 == 1 and right%2 == 0 and abs(left-right)==1)
    count = len(_records(h))
    if a.mode:
        ap = h.ap
        _require(type(ap) is ApFixture and count==0 and f._identifier(ap.evidence,32))
        _require(all(type(n) is int and n>0 for n in (ap.generation,ap.selected,ap.device)))
        _require(ap.device<2**48 and (ap.generation,ap.selected)==max(h.settings))
    else:
        _require(h.ap is None)
    g = h.boot+1+2*count
    _require(g+1 < 2**64)
    image = bytearray(empty_projection(h.pair))
    pack_into("<4Q",image,32,g,h.boot,count,count)
    for page in (19,26,33,34):
        pack_into("<QQ",image,_at(page)+8,*h.settings[int(page in (26,34))])
    root = bytearray(f.root(h.pair))
    root[60:64] = bytes(4)
    baseline = _insert(h,image,root) if count else None

    def physical(delta):
        p = root.copy()
        pack_into("<Q",p,32,g+delta)
        pack_into("<Q",p,REG+32,h.boot+delta)
        if count and h.boot+delta == _records(h)[-1].boot:
            end = _records(h)[-1]
            pack_into("<3Q",p,REG+56,end.device,end.selection,end.connection)
        return f._seal(p)

    current = physical(0)
    for delta in (-1,0):
        p = bytearray(physical(delta))
        if any(p[REG+56:REG+64]):
            p[REG+56:REG+64] = bytes(8)
            p[60:64] = bytes(4)
        bank = (g+delta-1)%2
        _block(image,7675+bank,1-delta,bank+1,g+delta,p)
    return Plan(g,bytes(image),current,physical(1),baseline)


def _inventory(image):
    """Offset index for both pass files. Absent ranges are verified all-zero.

    Per page: physical ID, offset to its 64-byte state header, body offset.
    Each root also lists the 114 permutation entries, 98 status links, all
    64 M1NO rows and catalog link. Status and source tables include empty rows.
    """
    rows = bytearray()
    for page in chain(range(19,35),range(38,64),range(2624,8192)):
        at = _at(page)
        body = at+64

        rows.extend(pack("<III",page,at,body))
        if page in (7675,7676):
            for start,width,count in ((144,1,114),(272,12,98),(REG+80,12,64),(CAT,24,1)):
                for i in range(count):
                    rows.extend(pack("<I",body+start+width*i))
        if page==38 or 3008<=page<=7672 or 7805<=page<=7902 or 7913<=page<=7928 or page in (7741,7773):
            start,width,count = (64,4,1008) if page>=7805 else (128,48,64) if page>=7741 else (64,192,21)
            for i in range(count):
                rows.extend(pack("<I",body+start+width*i))
    return bytes(rows)


def _save(path,data):
    with path.open("x+b",buffering=0) as stream:
        _append(stream,data)
    _require(path.read_bytes()==data)


def inspect(path,h,io):
    """One invocation per fresh protected directory. Failure never grants use."""
    plan = reconstruct(h)
    a,g = h.grant,plan.generation
    rights = Rights(h,True,True,True,True,True)
    edge = Edge(a.board,a.working,a.working,a.working,plan.current,True,True)
    _require(io.authorize(h)==rights and io.intact() is True)
    path.mkdir()
    expected = f.digest(plan.image)
    session = secrets.token_bytes(32)
    _require(f._identifier(session,32))
    params = pack("<Q32s6s24sQ32sBQ",a.trial,session,a.board,a.instance,g,expected,a.mode,a.boot)
    copies = []
    for n in (1,2):
        _require(io.intact() is True and io.survey()==edge)
        image,checksum = io.read(n)
        _require(io.survey()==edge and io.intact() is True)
        _require(type(image) is bytes and image==plan.image and checksum==expected==f.digest(image))
        dest = path/f"pass{n}.bin"
        _save(dest,image)
        copies.append(dest)
    index = _inventory(plan.image)
    _save(path/"inventory.bin",index)
    ticket = b"GET-OBS\0"+params+a.working+f.digest(h.pair)+expected*2+f.digest(index)
    if h.ap:
        ticket += h.ap.evidence
    _save(path/"ticket.bin",ticket)
    _require(io.authorize(h)==rights and io.intact() is True and io.survey()==edge)
    io.spend(ticket)

    def valid():
        _require(io.intact() is True and io.reread()==ticket)

    def archives():
        valid()
        _require(all(p.read_bytes()==plan.image for p in copies))
        _require((path/"ticket.bin").read_bytes()==ticket and (path/"inventory.bin").read_bytes()==index)
        valid()

    with (path/"exchange.bin").open("x+b",buffering=0) as log:
        archives()
        opened = io.launch()
        _require(type(opened) is int and 0 <= opened <= 500000)
        last = opened
        pending = bytearray(pack("<Q",opened))

        def transfer(expected,end,send=False,earliest=0):
            nonlocal last
            valid()
            if send:
                pending.extend(pack("<BH",1,len(expected))+expected)
                if expected.startswith(b"BASE-A") and len(expected)==125:
                    _append(log,bytes(pending))
                    pending.clear()
                valid()
                at = io.send(expected,end)
            else:
                data,at = io.receive(len(expected),end)
                _require(type(data) is bytes and data==expected)
                pending.extend(pack("<BH",0,len(data))+data)
            _require(type(at) is int and max(last,earliest) <= at <= end)
            pending.extend(pack("<Q",at))
            last = at
            valid()

        transfer(b"GET-OBS\0",opened+499999)
        transfer(params,opened+499999,True)
        ack = min(5000000,opened+4500000)
        transfer(b"BASE-W"+params,ack,earliest=opened+500000)
        archives()
        transfer(b"BASE-A"+params,ack,True)
        for code in (1,2,3):
            before = g if code == 1 else g+1
            body = pack("<QQBQ",before,g+1,code,len(_records(h)))
            transfer(b"BASE-C"+params[:70]+body+f.digest(plan.next_root),min(6000000,opened+5500000))
        archives()
        _append(log,bytes(pending)+b"DONE")
    return Result(a,g+1,session,plan.baseline)
