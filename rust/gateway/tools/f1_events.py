"""Offline AFO1 publication check for the F1.0 sequential RAW streams.

The caller supplies independently observed, ordered first notifications in
the trace (after resolving physical retransmissions) and the verified
BASE-C identity. No inference of source identity, physical reception,
clock bounds or flash descriptor bytes from the gateway's own stream.
Unsupported edits or loss stop verification. A match is local to this
projection, not approval of an experiment.
"""
from copy import copy
from zlib import crc32
import json
from dataclasses import dataclass, replace
from math import isfinite
from struct import pack, pack_into, unpack_from

from f1_observe import Receiver, Stop, _append, _element, _require, crc, digest


@dataclass(frozen=True)
class Baseline:
    positions: int
    page: bytes | tuple[bytes,...]
    source: bytes | dict[int,bytes]
    previous: int | None
    opening: bytes | None = None


@dataclass(frozen=True)
class Route:
    device: int
    selection: int
    connection: int
    source: int
    stream: int


@dataclass(frozen=True)
class Observed:
    number: int   # independent input.bin observation, not the board number
    payload: bytes
    route: Route | None = None


def _decode(raw):
    if len(raw) != 13:
        return 8
    dose,rate = unpack_from("<ff",raw,1)
    if not isfinite(rate) or rate < 0:
        return 9
    if rate > 1000:
        return 10
    if not isfinite(dose) or dose < 0:
        return 11
    return 0


def _prefix(body,s):
    dictionary,config = unpack_from("<QQ",body)
    src,revision = unpack_from("<QQ",body,40)
    index,mask = unpack_from("<II",body,120)
    _require(dictionary and config and src == s.source and revision and index and mask == 1)
    _require(not any(body[16:40]+body[56:120]))
    return dictionary,config,revision,index


def _source(body,s,board,stream=1):
    dictionary,config,revision,_ = _prefix(body,s)
    p = body[128:]
    _require(len(p) == 56 and unpack_from("<5Q",p) ==
             (s.device,s.source,config,dictionary,revision))
    for offset in (40,47):
        value = p[offset+1:offset+7]
        _require((p[offset] == 0 and not any(value))
                 or (p[offset] in (1,2) and value not in (bytes(6),b"\xff"*6)))
    if board is not None:
        _require(p[40:47] == b"\1"+board and p[47:54] == b"\1"+s.device.to_bytes(8,"big")[2:])
        _require(p[54:] == (bytes((1,1)) if stream==1 else bytes(2)))
    else:
        _require(p[40] == p[47] == 0)
    _require((p[54] == p[55] == 0) or (1 <= p[54] <= 64 and p[55] == 1))


def _gap(page):
    """Report an explicit cancellation, never replace it with a successful read."""
    for at in range(128,len(page),512):
        p = page[at:at+512]
        if p[114] != 7:
            continue
        n,first = unpack_from("<QQ",p)
        start,end = unpack_from("<QQ",p,128)
        reason = unpack_from("<I",p,116)[0]
        expected = bytearray(512)
        pack_into("<QQ",expected,0,n,first)
        pack_into("<IIHBBIIIQQ",expected,104,16,0,16,7,0,reason,0,8,start,end)
        _require(p == expected and reason in (1,2,3) and 0 < first == start <= n <= end
                 and n == unpack_from("<Q",page,56)[0]+(at-128)//512
                 and page[104] & 4 and unpack_from("<Q",page,88)[0] >= end-start+1)
        raise Stop(f"AFO1 cancelled {start}..{end}, reason {reason}")


def project_time(anchor,instance,boot,mono,epoch):
    """M1 §17 offset_us_v1, integer microseconds. External epoch is mandatory."""
    _require(type(anchor) is bytes and len(anchor)==128)
    clock,rev,b,t,utc,start,end,error,ppm,jump,quality,origin,model,dictionary,identity = (
        unpack_from("<4Qq3QIIBBBQ24s",anchor))
    _require(clock and rev and dictionary and b == boot and b and identity == instance)
    _require(type(epoch) is int and jump == epoch and model == 1 and not any(anchor[107:]))
    _require(quality == origin and origin in (1,2,3))
    _require(type(mono) is int and start <= t < end and start <= mono < end)
    delta = mono-t
    center = utc+delta
    uncertainty = error+(abs(delta)*ppm+999999)//1000000
    _require(-(1<<63) <= center-uncertainty <= center+uncertainty < 1<<63)
    return center,center-uncertainty,center+uncertainty


def interval(row,boot,when,seq,ver,basis):
    """core/loss.rs. The interval checksum uses IEEE CRC32, unlike AFM1."""
    _require(1<=row<=64 and boot and seq and ver and 0<basis<1<<56)
    body = pack("<I4QIQQB3x",row,boot,when,when,seq,ver,basis,0,24)
    return body+pack("<I",crc32(body))


def update_intervals(old,actions):
    """Remove in old numbering, add in new numbering. Positions start at one."""
    removed,added = set(),{}
    last = 0
    for kind,i,body in actions:
        _require(type(body) is bytes and len(body)==64 and body[60:]==pack("<I",crc32(body[:60])))
        if kind==2:
            _require(not added and last<i<=len(old) and old[i-1]==body)
            removed.add(i)
        else:
            _require(kind==1 and i>0 and (not added or i>last))
            added[i] = body
        last = i
    count = len(old)-len(removed)+len(added)
    _require(count<=16317 and (not added or last<=count))
    keep = iter(item for i,item in enumerate(old,1) if i not in removed)
    return tuple(added[i] if i in added else next(keep) for i in range(1,count+1))


@dataclass(frozen=True)
class LossHistory:
    """Unassigned local RAW losses with exact intervals, no common causes."""
    area: bytes
    instance: bytes
    body: bytes = b""
    intervals: tuple = ()
    streams: tuple = (1,8)

    def lose(self,gen,stream,boot,when,seq,version,order,reason):
        _require(type(self.area) is bytes and len(self.area)==24 and any(self.area))
        _require(stream != 8 and reason in (3,4) and len(self.intervals)<16317)
        streams = self.streams if stream in self.streams else self.streams+(stream,)
        _require(len(streams)<=64)
        row = streams.index(stream)+1
        count = len(self.intervals)
        item = interval(row,boot,when,seq,version,8*count+reason)
        body = bytearray(self.body or bytes(2944))
        pack_into("<4sI24sQ",body,0,b"F1L1",1,self.area,gen)
        pack_into("<Q",body,56,count+1)
        lower,upper = unpack_from("<QQ",body,80)
        pack_into("<QQ",body,80,min(order,lower or order),max(order,upper))
        prior,lo,_,hi = unpack_from("<4Q",body,96)
        if not count or prior==boot:
            pack_into("<4Q",body,96,boot,min(when,lo) if count else when,boot,max(when,hi))
            body[128] = 7
        else:
            body[96:128] = bytes(32)
            body[128] = 1
        body[132] = len(streams)
        body[136:160] = self.instance
        body[160:192] = digest(b"".join(pack("<Q24sI",i,self.instance,s)
                                      for i,s in enumerate(streams,1)))
        pack_into("<Q",body,192,count+1)
        offset = 384+24*(row-1)
        pack_into("<Q",body,offset,unpack_from("<Q",body,offset)[0]+1)
        return LossHistory(self.area,self.instance,bytes(body),self.intervals+(item,),streams)

    def pair(self,trial,page,element):
        _require(len(self.body)==2944)
        h = digest(b"".join(self.intervals))
        control = b"AFQ1"+self.body[4:200]+h+self.body[232:]
        header = pack("<3Q24s",trial,page,element,self.area)+self.body[32:40]
        return b"".join(b[:4]+header+digest(b)+h+bytes(4)+b for b in (self.body,control))


def expand_delta(base,body):
    """paths08 type 5 bit 4. Catalog identity and unpatched bytes are fixed."""
    _require(len(base)==2944 and len(body)>=269 and body[12:44]==base[8:40])
    count = body[76]
    _require(count<=2 and len(body)==269+43*count)
    result = bytearray(base)
    result[32:160],result[192:256] = body[77:205],body[205:269]
    last = 0
    for pos in range(269,len(body),43):
        row = body[pos]
        _require(last < row <= 64)
        last = row
        pos += 1
        different = False
        for start,size in ((256,2),(384,24),(1920,8),(2432,8)):
            dest = start+size*(row-1)
            value = body[pos:pos+size]
            different |= value != base[dest:dest+size]
            result[dest:dest+size] = value
            pos += size
        _require(different)
    _require(digest(result)==body[44:76])
    return bytes(result)


@dataclass(frozen=True)
class ClockControl:
    """Independently verified anchor, source and continuous segment per M1."""
    evidence: bytes
    source_index: int
    start: int
    end: int
    epoch: int


class _Chain:
    def __init__(self,session,observations):
        self.s,self.observations = session,observations
        self.generation = self.bound = session.generation
        self.pending = {}
        self.inputs = self.positions = self.highest = 0
        self.source = self.group = self.registration = self.back = None
        self.page = bytes(4096)
        self.opening = self.diagnostic = self.descriptor = self.last_root = None
        self.previous = self.connection = self.config = None
        self.session = self.order = 0
        self.sources,self.sequences = {},{}

        self.pages,self.locations,self.results = {},{},{}
        self.clocks,self.bounds,self.controls = {},{},{}
        self.loss = None
        self.fragment = b""
        self.actions = ()
        self.loss_start = self.victim = None
        self.loss_count = 0
        self.summary_link = self.corrected_link = 0
        self.losses = []

    def _insert(self,slot,gen):
        # core/src/afm.rs. Replacement changes neither slot count nor its location.
        physical = self.positions if self.victim is None else self.victim
        logical,index = divmod(physical,21)
        _require(logical < 4665)
        page = bytearray(self.pages.get(logical,bytes(4096)))
        pack_into("<4sH",page,0,b"AFM1",1)
        pack_into("<Q",page,32,logical)
        used = unpack_from("<H",page,56)[0]
        if self.victim is None:
            _require(index==used)
            used += 1
            self.positions += 1
        else:
            _require(index<used)
        stream,version,seq = unpack_from("<IIQ",slot,32)
        _require((stream,seq,version) not in self.locations)
        self.locations[stream,seq,version] = physical
        pack_into("<QHHI",page,48,gen,used,192,0)
        page[64+index*192:256+index*192] = slot
        page[60:64] = crc(page)
        self.changed = logical
        self.pages[logical] = self.page = bytes(page)
        self.victim = None

    def _lookup(self,stream,pos,version):
        key = stream,pos,version
        _require(key in self.locations)
        physical = self.locations[key]
        logical,index = divmod(physical,21)
        return physical,self.pages[logical][64+192*index:256+192*index]

    def _summary_part(self,item,seq,first,gen,flags):
        _require(self.loss and not self.group and not self.actions and not self.back
                 and not self.registration and self.victim is None and gen==self.generation+1)
        offset = len(self.fragment)
        _require(offset<3072 and (seq-first)*384==offset)
        header = bytearray(128)
        pack_into("<3Q",header,0,seq,first,gen)
        header[32:40] = item[32:40]
        bits = 32 if offset==0 else 8 if offset==2688 else 0
        pack_into("<IIHBBIII",header,104,3072,offset,384,6,0,5,0,bits)
        _require(item[:128]==header)
        if offset==0:
            self.fragment_header = first,item[32:40]
        _require(self.fragment_header==(first,item[32:40]))
        self.fragment += item[128:]
        if len(self.fragment)==3072:
            prefix = bytearray(128)
            prefix[16:40] = self.loss.area
            pack_into("<QQ",prefix,104,1,gen)
            pack_into("<I",prefix,124,16)
            _require(self.fragment[:128]==prefix)

    def _intervals(self,item,seq,gen,flags,body):
        _require(self.loss and gen==self.generation+1 and not self.group and not self.back
                 and not self.registration and self.victim is None)
        _require(not any(item[24:32]+item[40:104]+item[115:124]) and len(body)>=4)
        _require(flags==(8 if self.fragment or self.actions else 40))
        _require(not self.fragment or len(self.fragment)==3072)
        count = body[3]
        _require(1<=count<=3 and len(body)==4+count*104 and not any(body[count:3]))
        if self.loss_start is None:
            self.loss_start = seq
        for i in range(count):
            start = 4+i*104
            area,revision,k,record = unpack_from("<24sQQ64s",body,start)
            _require(area==self.loss.area and body[i] in (1,2))
            if body[i]==1:
                _require(revision==gen)
            else:
                _require(self.loss.body and revision==unpack_from("<Q",self.loss.body,32)[0])
            _require(len(self.actions)<32634)
            self.actions += ((body[i],k,record),)

    def _evict(self,seq,gen,key,flags,body,reason):
        _require(self.actions and len(body)>=77 and flags in (14,30) and gen==self.generation+1)
        _require(unpack_from("<IQ",body)==(seq-self.loss_start,self.loss_start))
        pos,order,boot,stream,version = key
        physical,slot = self._lookup(stream,pos,version)
        _require(version==1 and (stream,pos,2) not in self.locations and reason==4)
        _require(unpack_from("<QQ",slot,48)==(order,boot))
        _require(self.evictions.get(gen)==(stream,pos,version,reason))
        if flags==30:
            _require(not self.fragment)
            summary = expand_delta(self.loss.body,body)
        else:
            _require(len(self.fragment)==3072 and len(body)==77 and not body[76])
            summary = self.fragment[128:]
            _require(body[12:44]==summary[8:40] and digest(summary)==body[44:76])
        mono = unpack_from("<Q",slot,64)[0]
        next_loss = self.loss.lose(gen,stream,boot,mono,pos,version,order,reason)
        _require(next_loss.body==summary)
        _require(next_loss.intervals==update_intervals(self.loss.intervals,self.actions))
        self.loss = next_loss
        self.losses.append((seq,next_loss))
        self.summary_link = 2*self.loss_count+1
        self.loss_count += 1
        self.victim = physical
        self.victim_stream = stream
        del self.locations[stream,pos,version]
        self.results.pop((stream,pos),None)
        self.loss_start,self.actions,self.fragment = None,(),b""

    def _clock(self,body,stream,gen):
        _require(len(body)==256 and gen==self.generation+1 and not self.group and not self.back)
        anchor = body[128:]
        k = unpack_from("<I",body,120)[0]
        control = self.controls.get(k)
        _require(65<=k<=96 and k not in self.clocks and type(control) is ClockControl)
        _require(type(control.evidence) is bytes and anchor==control.evidence)
        _require(control.source_index in self.catalog and self.catalog[control.source_index][0]==stream)
        clock,rev,boot,when = unpack_from("<4Q",anchor)
        start,end = unpack_from("<QQ",anchor,40)
        _require(0 < boot <= self.s.boot and control.start<=start<=when<end<=control.end)
        _require(all(src[:8]!=anchor[75:83] for _,src in self.catalog.values()))
        _require(all(c.evidence[75:83]!=anchor[75:83] for c in self.clocks.values()))
        project_time(anchor,self.s.instance,boot,when,control.epoch)
        prefix = bytearray(128)
        prefix[:8] = anchor[75:83]
        pack_into("<QQ",prefix,72,clock,rev)
        pack_into("<II",prefix,120,k,4)
        _require(body[:128]==prefix)
        self.clocks[k] = control
        self.generation = gen
        self.last_root = self.descriptor = None

    def _refine(self,body,key,gen,dev,src):
        _require(len(body)==320 and gen==self.generation+1 and not self.group and not self.back)
        pos,order,boot,stream,version = key
        _require(version==2 and (stream,pos,2) not in self.locations)
        _,prior = self._lookup(stream,pos,1)
        _require(unpack_from("<QQ",prior,48)==(order,boot))
        k = unpack_from("<I",body,156)[0]
        _require(k in self.clocks)
        control = self.clocks[k]
        ix = control.source_index
        _require((stream,ix) in self.sources and unpack_from("<I",prior,28)[0]==ix)
        source = self.sources[stream,ix]
        _require(unpack_from("<QQ",source,128)==(dev,src))
        prefix = bytearray(source[:128])
        prefix[72:88] = control.evidence[:16]
        prefix[:8] = control.evidence[75:83]
        pack_into("<II",prefix,120,k,5)
        _require(body[:128]==prefix and prefix[:8]==control.evidence[75:83])
        mono = unpack_from("<Q",prior,64)[0]
        bounds = project_time(control.evidence,self.s.instance,boot,mono,control.epoch)
        expected = bytearray(prior)
        pack_into("<I",expected,28,k)
        pack_into("<I",expected,36,2)
        pack_into("<q",expected,72,bounds[0])
        expected[88],expected[92] = 1,4
        _require(body[128:]==expected)
        self.bounds[stream,pos,2] = bounds
        self._insert(expected,gen)
        self.back,self.generation = True,gen

    def _restore(self,body,gen):
        # gateway/src/afm_store.rs Root::encode. Header checksums depend on
        # untransmitted descriptors. Check descriptor equality, not their CRC.
        _require(self.back and gen == self.generation+1 and len(body) == 320)
        logical = self.changed
        for i in (0,1):
            expected = pack("<4sBBH24sQH4sHIHBBI",b"M1RT",1,1-i,len(self.pages),
                            self.s.instance,gen-1+i,logical,self.page[60:64],65535,0,1,0,1,0)
            _require(body[i*64:i*64+60] == expected)
        _require(body[128:160] == body[160:192] != bytes(32))
        _require(body[192:] == digest(self.page)*2+bytes(64))
        self.back = None
        self.generation = gen

        self.last_root = body[64:128],body[160:192]
        self.descriptor = None

    def _diagnose(self,body,gen,n):
        _require(not self.back and not self.registration and not self.diagnostic)
        _require(gen == self.generation+1 and n in self.pending and len(body)==320)
        _,_,fmt,handle = self.pending[n]
        reason = 1 if not handle else 7 if fmt != 1 else _decode(self.observations[n-1].payload)
        _require(reason and not any(body[192:]))
        before = self.descriptor or self.descriptors.get(gen-1)
        _require(type(before) is bytes and len(before)==4032)
        if self.last_root:
            _require(self.last_root == (body[:64],digest(before)))
        # ingress_log.rs BASE = events::END. Only a clean rejection without
        # timer, overflow or loss has a ticket equal to the input number.
        at = 3970
        prior = before[at:at+56]
        _require(prior == bytes(56) or prior[:6] == b"M1RX\1\0")
        rejected,ticket = unpack_from("<Q",prior,8)[0],unpack_from("<Q",prior,48)[0]
        _require(ticket < n and rejected < 2**64-1)
        updated = bytearray(before)
        updated[at:at+5] = b"M1RX\1"
        updated[at+6] = reason
        pack_into("<Q",updated,at+8,rejected+1)
        pack_into("<Q",updated,at+48,n)
        for i,descriptor in enumerate((before,updated)):
            root = body[64*i:64*i+64]
            _require(body[128+32*i:160+32*i] == digest(descriptor)
                     and root[60:] == crc(root[:60]+bytes(4)+descriptor))
            _require(root[:6] == b"M1RT\1\0" and root[8:32] == self.s.instance
                     and unpack_from("<Q",root,32)[0]==gen+i-1)
        _require(body[:32]==body[64:96] and body[40:60]==body[104:124])
        if not self.positions:
            _require(body[6:8]==bytes(2) and body[40:60] ==
                     pack("<HIHIHBBI",65535,0,65535,0,1,0,1,0))
        self.last_root = body[64:128],body[160:192]
        self.descriptor = bytes(updated)
        self.diagnostic = (n,reason)
        self.generation = gen

    def _event(self,body,when,key,gen):
        _require(len(body)==320 and gen==self.generation+1 and not self.back)
        pos = self.sequences.get(8,0)+1
        _require(key == (pos,self.order+1,self.s.boot,8,1) and pos<=2562)
        _require(self.config and body[:128] == pack("<QQ104xII",2,self.config,97,0))
        p = bytearray(192)
        pack_into("<II4Q8xQ5xBH",p,0,8,1,pos,self.order+1,self.s.boot,when,self.config,1,128)
        pack_into("<Q",p,72,1)
        p[96:120]=self.s.instance
        p[120]=p[140]=1
        pack_into("<Q",p,152,self.s.boot)
        if self.opening is None:
            _require(self.previous is not None and self.previous+6_000_000 < when)
            begin = self.previous+6_000_000
            self.opening = pos,begin
            p[64]=p[68]=p[141]=5
            pack_into("<Q",p,80,begin)
        else:
            first,begin = self.opening
            _require(when == self.previous and (begin is None or when >= begin) and not self.registration)
            p[64]=p[68]=11
            p[141],p[168]=(22 if begin is None else 23),1
            pack_into("<QQ",p,80,begin or 0,when)
            pack_into("<Q",p,160,first)
            self.opening = None
        _require(p == body[128:])
        self.sequences[8] = pos
        self.order += 1
        self.generation = gen
        self.descriptor = self.last_root = None

    def element(self,item,expected,selected):
        s = self.s
        seq,first,gen,n,when,dev,choice,conn,src,pos,order,boot = unpack_from("<12Q",item)
        stream,ver,total,offset,size,kind,m1,code,status,flags = unpack_from("<4IHBB3I",item,96)
        _require(seq == expected and when <= selected and gen <= self.bound)
        self.summary_link = self.corrected_link = 0
        if kind==6 and code==5:
            self._summary_part(item,seq,first,gen,flags)
            return 0,0,s.connection,s.source
        _require(first==seq)
        _require(not (self.fragment or self.actions) or kind in (8,5))
        _require(self.victim is None or (kind==3 and m1==1 and stream==self.victim_stream))
        _require(total == size <= 384 and offset == 0 and not any(item[128+size:]))
        body = item[128:128+size]
        key = pos,order,boot,stream,ver
        _require(self.group is None or kind == 3)
        if kind==8:
            self._intervals(item,seq,gen,flags,body)
            return 0,0,s.connection,s.source
        if kind==5:
            _require(m1==1 and status==41 and not any((n,dev,choice,conn,src)))
            self._evict(seq,gen,key,flags,body,code)
            return 0,0,s.connection,s.source
        if kind==6 and code==3:
            _require(flags==104 and not self.registration and not self.diagnostic
                     and not any((n,dev,choice,conn,src,pos,order,boot,ver,m1,status)))
            self._clock(body,stream,gen)
            return 0,0,s.connection,s.source
        if kind==4:
            _require(flags==110 and status==9 and m1==1 and not self.registration
                     and not self.diagnostic and not any((n,choice,conn,code)))
            self._refine(body,key,gen,dev,src)
            self.corrected_link = self.results.get((stream,pos),0)
            _require(self.corrected_link)
            return 0,0,s.connection,src
        if kind == 6 or n:
            _require(kind == 6 or n <= len(self.routes))
            route = self.by_stream.get(stream) if kind == 6 else self.routes[n-1]
            _require(route is not None)
            s = replace(s,device=route.device,selection=route.selection,
                        connection=route.connection,source=route.source)
        if kind in (1,2):
            _require(gen == self.generation and 0 < n <= len(self.observations))
            raw = self.observations[n-1].payload
            if kind == 1:
                _require(body[40:] == raw)
            else:
                _require(n in self.pending)
                _,_,fmt,handle = self.pending[n]
                rejection = 1 if not handle else 7 if fmt != 1 else _decode(raw)
                if code == 0:
                    _require(not rejection and self.registration == (n,key) and not self.back)
                    self.registration = None
                elif code == 14:
                    _require(not rejection)
                else:
                    _require(self.diagnostic == (n,code))
                    self.diagnostic = None
                    _require(code == rejection and code and
                             (not self.registration or self.registration[0] != n))
            self.inputs = _element(item,replace(s,generation=gen),expected,selected,
                                   self.inputs,self.pending)
        elif kind == 6:
            _require(gen == self.generation+1 and not self.back and code == 1 and flags == 40
                     and size == 184 and (dev,src) == (s.device,s.source)
                     and not any((n,choice,conn,pos,order,boot,ver,m1,status)))
            _source(body,s,self.board,stream)
            index = unpack_from("<I",body,120)[0]
            _require(0 < index <= 64 and self.catalog.get(index,(stream,body))==(stream,body))
            _require(self.sources.get((stream,index)) in (None,body))
            _require(all((other==stream)==(src[128:144]==body[128:144])
                         for other,src in self.catalog.values()))
            self.catalog[index] = (stream,body)
            self.group = (stream,body)
        elif kind == 3 and m1 == 5:
            _require(not self.group and flags == 110 and not any((n,dev,choice,conn,src,code,status)))
            self._event(body,when,key,gen)
        elif kind == 3:
            _require(gen == self.generation+1 and not self.registration and not self.back)
            _require(n in self.pending and size == 320 and code == 0 and m1 == 1 and status == 41)
            _require((dev,choice,conn,src) == (s.device,s.selection,s.connection,s.source))
            _require(flags == (79 if self.group or self.victim is not None else 111))
            _require(stream == route.stream)
            _require(not self.group or self.group[0] == stream)
            local = unpack_from("<I",body,120)[0]
            source = self.group[1] if self.group else self.sources.get((stream,local))
            _require(source and body[:128] == source[:128])
            _,config,_,index = _prefix(body,s)
            start,length,fmt,handle = self.pending[n]
            payload = self.observations[n-1].payload
            _require(when >= start and handle and fmt == 1 and length == 13 and not _decode(payload))
            _require(key == (self.sequences.get(stream,0)+1,self.order+1,s.boot,stream,1))
            if self.connection != conn:
                _require(self.connection is None or conn > self.connection)
                self.connection = conn
                self.session += 1
                self.previous = None
            self.sequences[stream] = pos
            self.order = order
            slot = body[128:]
            expected_slot = bytearray(192)
            pack_into("<24sB3xIII4Q",expected_slot,0,s.instance,1,index,stream,ver,pos,order,boot,start)
            pack_into("<Q5xBH",expected_slot,80,config,1,64)
            expected_slot[96:109] = payload
            pack_into("<QQ",expected_slot,112,self.session,src)
            _require(self.previous is None or self.previous <= start)
            pack_into("<Q",expected_slot,128,0 if self.previous is None else start-self.previous)
            self.previous,self.config = start,config
            _require(slot == expected_slot)
            self._insert(slot,gen)
            self.results[stream,pos] = seq
            self.sources[(stream,index)],self.group = source,None
            self.registration,self.back = (n,key),True
            self.generation = gen
        elif kind == 9 and code == 2:
            _require(flags==105 and n and not any((dev,choice,conn,src,*key,m1,status)))
            self._diagnose(body,gen,n)
        elif kind == 9:
            _require(flags == 104 and code == 1 and not any((n,dev,choice,conn,src,*key,m1,status)))
            self._restore(body,gen)
        else:
            raise Stop(f"AFO1 unsupported element {kind}")
        return n,self.observations[n-1].number if n else 0,s.connection,s.source


class RawReceiver(Receiver):
    def __init__(self,path,session,observations,*,board=None,descriptors=None,baseline=None,
                 area=None,evictions=None,controls=None):
        super().__init__(path,session)
        _require(type(observations) is tuple)
        prev = 0
        for item in observations:
            _require(type(item) is Observed and type(item.number) is int and prev < item.number < 2**64
                     and type(item.payload) is bytes and len(item.payload) <= 344)
            prev = item.number
        _require(board is None or (type(board) is bytes and len(board)==6 and session.device < 2**48))
        self.chain = _Chain(session,observations)
        self.chain.board = board
        self.chain.evictions = dict(evictions or {})
        self.chain.controls = dict(controls or {})
        if area is not None:
            _require(type(area) is bytes and len(area)==24 and any(area))
            self.chain.loss = LossHistory(area,session.instance)
        self.chain.descriptors = dict(descriptors or {})
        routes,by_stream,by_conn = [],{},{}
        for item in observations:
            route = item.route or Route(session.device,session.selection,session.connection,session.source,1)
            _require(type(route) is Route and all(type(v) is int and 0<v<2**64
                                                for v in vars(route).values()))
            _require(route.stream < 2**32 and route.stream != 8 and route.device < 2**48)
            prev = by_stream.setdefault(route.stream,route)
            _require((prev.device,prev.source) == (route.device,route.source))
            _require(by_conn.setdefault(route.connection,route) == route)
            routes.append(route)
        self.chain.routes,self.chain.by_stream = routes,by_stream
        self.chain.catalog = {}
        if baseline is not None:
            self._baseline(baseline)
        self.complete = False
        self.gap = None
        self.checks = 0

    def _baseline(self,base):
        # Verified dense RAW prefix. A previous catalog never replaces the
        # mandatory type 6 evidence in a new boot.
        _require(type(base) is Baseline and type(base.positions) is int
                 and 0 < base.positions <= 97965 and base.previous is None)
        pages = (base.page,) if type(base.page) is bytes else base.page
        catalog = {1:base.source} if type(base.source) is bytes else base.source
        _require(type(pages) is tuple and len(pages)==(base.positions+20)//21
                 and type(catalog) is dict and 0 < len(catalog) <= 64
                 and set(catalog)==set(range(1,len(catalog)+1)))
        c = self.chain
        streams,devices,revisions = {},{},set()
        for index in range(1,len(catalog)+1):
            body = catalog[index]
            _require(type(body) is bytes and len(body)==184)
            device,src = unpack_from("<QQ",body,128)
            _require(0 < device < 2**48 and src and devices.setdefault(device,src)==src)
            stream,known = streams.setdefault(src,(1 if index==1 else 0x80000000|index,device))
            _require(known==device)
            s = replace(self.s,device=device,source=src)
            _source(body,s,c.board,stream)
            rev,_,_,local = _prefix(body,s)
            _require(local==index and rev not in revisions)
            revisions.add(rev)
            c.catalog[index] = stream,body
        last_boot = last_time = last_stream = 0
        seen = set()
        for logical,page in enumerate(pages):
            _require(type(page) is bytes and len(page)==4096)
            count = min(base.positions-c.positions,21)
            expected = bytearray(4096)
            pack_into("<4sH26xQ",expected,0,b"AFM1",1,logical)
            for i in range(count):
                offset = 64+i*192
                slot = page[offset:offset+192]
                index,stream,version,pos,order,boot,when = unpack_from("<III4Q",slot,28)
                session,src,interval = unpack_from("<3Q",slot,112)
                _require(index in c.catalog and (index in seen or index==len(seen)+1))
                seen.add(index)
                known,source = c.catalog[index]
                _require(stream==known and src==unpack_from("<Q",source,40)[0])
                _require(0 < boot < self.s.boot and last_boot <= boot and
                         (last_boot!=boot or when>=last_time))
                _require(session==c.session+1 or (session==c.session and boot==last_boot
                         and stream==last_stream))
                _require(interval==0 or (session==c.session and interval==when-last_time))
                _require(version==1 and pos==c.sequences.get(stream,0)+1 and order==c.order+1)
                config = unpack_from("<Q",source,8)[0]
                _require(not _decode(slot[96:109]))
                pack_into("<24sB3xIII4Q",expected,offset,self.s.instance,1,index,stream,
                          version,pos,order,boot,when)
                pack_into("<Q5xBH",expected,offset+80,config,1,64)
                expected[offset+96:offset+109]=slot[96:109]
                pack_into("<3Q",expected,offset+112,session,src,interval)
                c.sequences[stream],c.order,c.session = pos,order,session
                c.locations[stream,pos,version] = c.positions
                c.positions += 1
                last_boot,last_time,last_stream = boot,when,stream
            gen = last_boot+2*c.positions
            _require(gen < self.s.generation)
            pack_into("<QHH",expected,48,gen,count,192)
            expected[60:64] = crc(expected)
            _require(page==expected)
            c.pages[logical] = c.page = page
        _require(seen==set(catalog))
        if base.opening is not None:
            # One independently verified open interval inherited from prior boot.
            _require(type(base.opening) is bytes and len(base.opening)==192)
            at = unpack_from("<Q",base.opening,32)[0]
            _require(at >= last_time)
            event = bytearray(192)
            pack_into("<II4Q8xQ5xBH",event,0,8,1,1,c.order+1,last_boot,at,config,1,128)
            event[64]=event[68]=9
            pack_into("<QQ",event,72,1,at)
            event[96:120] = self.s.instance
            event[120]=event[140]=1
            event[141]=5
            pack_into("<Q",event,152,last_boot)
            _require(event==base.opening)
            c.order += 1
            c.opening,c.sequences[8] = (1,None),1

    def __enter__(self):
        super().__enter__()
        try:
            self.check = self._files.enter_context((self.path/"check.bin").open("x+b",buffering=0))
            self.summaries = self._files.enter_context(
                (self.path/"summaries.bin").open("x+b",buffering=0))
            return self
        except BaseException:
            self._files.close()
            self.active = False
            raise

    @property
    def generation(self):
        return self.chain.generation

    def _verify(self,page):
        _require(128 <= len(page) <= 32384 and page[:6] == b"AFO1\x01\0")
        count = unpack_from("<H",page,6)[0]
        _require(len(page) == 128+count*512 and page[8:32] == self.s.instance)
        _require(crc(page[:108]+bytes(4)+page[112:]) == page[108:112])
        boot,first,end,start,a,b,finish,missed,highest,flags,_,allocated,selected = unpack_from(
            "<9QIIQQ",page,32)
        _require(boot == self.s.boot)
        _gap(page)
        if missed or flags:
            raise Stop(f"AFO1 incomplete: flags {flags}, missed {missed}")
        _require(self.time <= selected <= finish and self.chain.bound <= a == b)
        _require(self.allocated <= allocated and self.published <= end <= allocated)
        _require(first == max(1,allocated-4095) and first <= self.cursor+1)
        _require(count == min(63,end-self.cursor) and start == (self.cursor+1 if count else 0))
        state = copy(self.chain)
        state.pending = self.chain.pending.copy()
        state.sources = self.chain.sources.copy()
        state.catalog = self.chain.catalog.copy()
        state.sequences = self.chain.sequences.copy()
        state.pages = self.chain.pages.copy()
        state.results = self.chain.results.copy()
        state.locations = self.chain.locations.copy()
        state.clocks = self.chain.clocks.copy()
        state.bounds = self.chain.bounds.copy()
        state.losses = []
        state.bound = a
        links = []
        for i in range(count):
            p = page[128+i*512:640+i*512]
            links.append((digest(p),*state.element(p,start+i,selected),state.corrected_link,state.summary_link))
        _require(state.highest <= highest <= allocated and state.inputs <= highest)
        state.highest = highest
        if self.cursor+count == allocated:
            _require(state.inputs == highest)
        return state,links,finish,allocated,end

    def ingest(self,page,low,high):
        _require(self.active and type(page) is bytes and type(low) is int and type(high) is int
                 and 0 <= low <= high < 2**64)
        self.active = False
        if page == self.last:
            if self.chain.losses:
                self.summaries.seek(-6144*len(self.chain.losses),2)
                for seq,summary in self.chain.losses:
                    _require(self.summaries.read(6144)==summary.pair(self.s.trial,self.summary_page,seq))
            self._save(page,low,high,1,self.cursor)
            self.active = True
            return self.cursor
        self.complete = False
        try:
            state,links,finish,allocated,end = self._verify(page)
        except Stop as exc:
            self.gap = (self.cursor+1,low,high,str(exc))
            self._save(page,low,high,4,self.cursor)
            detail = json.dumps(dict(event="unverified",detail=str(exc)),
                                separators=(",",":")).encode()
            marker = bytearray(1024)
            pack_into("<4sBBH11Q",marker,0,b"F1O1",3,3,len(detail),self.s.trial,self.count+1,
                      self.s.boot,self.s.connection,self.s.source,0,low,high,
                      self.count if len(page) <= 32384 else 0,0,0)
            marker[128:128+len(detail)] = detail
            marker[96:128] = digest(marker[:96]+marker[128:])
            _append(self.log,marker)
            raise
        self.summary_page = self.count+1
        for seq,summary in state.losses:
            _append(self.summaries,summary.pair(self.s.trial,self.count+1,seq))
        cells = bytearray()
        for i,(sha,n,number,conn,src,corrected,link) in enumerate(links,1):
            cell = bytearray(1024)
            pack_into("<4sBBH11Q",cell,0,b"F1O1",2,1,120,self.s.trial,self.checks+i,
                      self.s.boot,conn,src,number,low,high,self.count+1,i,number)
            pack_into("<32s4Q",cell,128,sha,n,number,number,int(bool(number)))
            pack_into("<QQ",cell,232,corrected,link)
            cell[96:128] = digest(cell[:96]+cell[128:])
            cells.extend(cell)
        if cells:
            _append(self.check,bytes(cells))
        self._save(page,low,high,1,self.cursor+len(links))
        self.chain,self.checks = state,self.checks+len(links)
        self.cursor,self.inputs,self.pending = self.cursor+len(links),state.inputs,state.pending
        self.time,self.allocated,self.published = finish,allocated,end
        self.complete = (not links and self.cursor == allocated and not state.pending
                         and not state.opening and not state.diagnostic
                         and not state.fragment and not state.actions and state.victim is None
                         and not state.back and not state.group and state.generation == state.bound
                         and state.inputs == len(state.observations))
        self.last,self.active = page,True
        return self.cursor
