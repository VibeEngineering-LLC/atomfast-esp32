"""F1 AFO1 PC reader for short BLE inputs and their results only.

An external observer supplies the BASE-C session, source and clock bounds.
A transport cursor certifies saved bytes, not independent BLE observation,
key existence, a complete generation history or acceptance of an experiment.
"""
from contextlib import ExitStack
from dataclasses import dataclass
import json
import os
from pathlib import Path
from struct import pack_into, unpack_from

from f1_install import _crc as crc, digest
from f1_journal import Stop, _append


def _require(condition):
    if not condition:
        raise Stop("AFO1 evidence conflict")


UUIDS = bytes.fromhex("63462a4ac28c4ffd87a42d23a1c72581"
                      "70bc767e7a1a430481ed14b9af54f7bd")


@dataclass(frozen=True)
class Session:
    trial: int
    instance: bytes
    boot: int
    generation: int
    device: int
    selection: int
    connection: int
    source: int


def _element(item, s, expected, selected, inputs, pending):
    seq, first, generation, n, when, dev, choice, conn, src, pos, order, boot = unpack_from("<12Q",item)
    stream, version, total, offset, size, kind, m1, code, status, flags = unpack_from("<4IHBB3I",item,96)
    _require(seq == first == expected and generation == s.generation and when <= selected)
    _require((dev,choice,conn,src) == (s.device,s.selection,s.connection,s.source))
    _require(offset == 0 and total == size <= 384 and not any(item[128+size:]))
    if kind == 7:
        raise Stop("AFO1 cancelled reservation")
    if kind == 1:
        _require(n == inputs+1 and size >= 40 and flags == 9)
        _require(not any((pos,order,boot,stream,version,m1,status)))
        body = item[128:128+size]
        handle, fmt, address_type, declared, reserved = unpack_from("<HBBHH",body,32)
        _require(reserved == 0 and declared+40 == size)
        _require((handle and code == 0 and body[:32] == UUIDS)
                 or (not handle and code == 1 and body[:32] == bytes(32)))
        pending[n] = (when, declared, fmt, handle)
        return n
    _require(kind == 2 and not size and n in pending and code <= 14)
    started, length, fmt, handle = pending[n]
    _require(when >= started)
    if not code:
        _require(length == 13 and fmt == 1 and handle and flags == 11
                 and m1 == 1 and boot == s.boot and pos and stream and order and version and not status)
    else:
        _require(flags == 9 and not any((pos,order,boot,stream,version,m1,status)))
        if code == 8:
            _require(length != 13 and fmt == 1 and handle)
    if code != 14:
        del pending[n]
    return inputs


class Receiver:
    """One new private directory per attempt. A torn write closes this writer."""
    def __init__(self, path, session):
        self.path = Path(path)
        self.s = session
        _require(type(session) is Session and type(session.instance) is bytes
                 and len(session.instance) == 24 and session.instance not in (bytes(24), b"\xff"*24))
        for n in (session.trial,session.boot,session.generation,session.device,
                  session.selection,session.connection,session.source):
            _require(type(n) is int and 0 < n < 2**64)
        self.cursor = self.inputs = self.count = self.time = self.allocated = self.published = 0
        self.pending = {}
        self.last = None
        self.active = False
        self._files = ExitStack()

    def __enter__(self):
        self.path.mkdir()
        with ExitStack() as files:
            self.pages = files.enter_context((self.path/"pages.bin").open("x+b",buffering=0))
            self.log = files.enter_context((self.path/"log.bin").open("x+b",buffering=0))
            self._files = files.pop_all()
        self.active = True
        return self

    def __exit__(self,*exc):
        self.active = False
        self._files.close()

    def _parse(self,page):
        _require(128 <= len(page) <= 32384 and page[:6] == b"AFO1\x01\0")
        count = unpack_from("<H",page,6)[0]
        _require(len(page) == 128+count*512 and page[8:32] == self.s.instance)
        _require(crc(page[:108]+bytes(4)+page[112:]) == page[108:112])
        if page == self.last:
            return self.cursor,self.inputs,self.pending,self.time,self.allocated,self.published
        boot,first,end,start,a,b,finish,missed,highest,flags,_,allocated,selected = unpack_from(
            "<9QIIQQ",page,32)
        _require(boot == self.s.boot and a == b == self.s.generation and not flags and not missed)
        _require(self.time <= selected <= finish and self.allocated <= allocated and
                 self.published <= end <= allocated and first == max(1,allocated-4095))
        _require(first <= self.cursor+1 and count == min(63,end-self.cursor)
                 and start == (self.cursor+1 if count else 0))
        inputs, pending = self.inputs, self.pending.copy()
        for i in range(count):
            at = 128+i*512
            inputs = _element(page[at:at+512],self.s,start+i,selected,inputs,pending)
        _require(inputs <= highest <= allocated)
        if self.cursor+count == allocated:
            _require(inputs == highest)
        return self.cursor+count,inputs,pending,finish,allocated,end

    def ingest(self,page,low,high):
        _require(self.active and type(page) is bytes and type(low) is int and type(high) is int
                 and 0 <= low <= high < 2**64)
        self.active = False
        try:
            state = self._parse(page)
        except Stop:
            self._save(page, low, high, 4, self.cursor)
            self.active = len(page) <= 32384
            raise
        self._save(page, low, high, 1, state[0])
        self.cursor,self.inputs,self.pending,self.time,self.allocated,self.published = state
        self.last = page
        self.active = True
        return self.cursor

    def _save(self,page,low,high,result,cursor):
        n = self.count+1
        detail = json.dumps(dict(length=len(page),sha256=digest(page).hex(),cursor=cursor),
                            separators=(",",":")).encode()
        cell = bytearray(1024)
        pack_into("<4sBBH11Q",cell,0,b"F1O1",5,result,len(detail),self.s.trial,n,
                  self.s.boot,self.s.connection,self.s.source,0,low,high,
                  n if len(page) <= 32384 else 0,0,0)
        cell[128:128+len(detail)] = detail
        cell[96:128] = digest(cell[:96]+cell[128:])
        if len(page) <= 32384:
            _append(self.pages,page.ljust(32768,b"\0"))
        _append(self.log,cell)
        self.count = n
