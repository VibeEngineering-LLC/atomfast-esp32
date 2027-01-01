"""F02 local authorization ledger. No implicit permits and no device access.

Provide independently protected directories and an anchor that the data
writer's adversary cannot replace, truncate, delete or rewind. A local file
cannot detect simultaneous rollback of both stores. Create exactly once at
provisioning. A missing or damaged ledger is never recreated on reopen.

The trusted authorize(request, sequence, head, nonce) callback must check an
independent one-use assignment and the lead's exact confirmation against
the original evidence, then return Order and Approval. These records bind
the decision, they do not authenticate a caller. Never manufacture them
from an untrusted request. The custody_probe(target_or_identify) callback
must check live uninterrupted exclusive physical custody, including after
restart. A stopped ROM and its readback need their own checks. No CLI,
default approval, automatic reconciliation or reset.

Reflashing requires explicit authorize_reflash and hold_reflash callbacks.
The first must check the entire reflash request including stub, backup and
single-use decision. The second checks live power and custody of this exact
operation in addition to the existing session probe. No implicit delegation.
"""
from contextlib import ExitStack
from dataclasses import dataclass, fields, is_dataclass
import json
import os
import re
from pathlib import Path
from secrets import token_bytes
from struct import pack
from threading import get_ident
from typing import get_args, get_origin
from types import UnionType

import f1_install as f
from f1_journal import _append, _lock, _require
import f1_modes as m
from f1_prepare import Prepare
import f1_readback as r
import f1_stage as st
import f1_transport as transport
import f1_reflash as rf


@dataclass(frozen=True)
class Order:
    task_id: bytes
    session_id: bytes
    sequence: int
    head: bytes
    request: bytes


@dataclass(frozen=True)
class Approval:
    task_id: bytes
    sequence: int
    head: bytes
    request: bytes
    nonce: bytes
    evidence: bytes


_STAGE = (st.Request,st.ServiceRequest)
_TYPES = {cls.__module__+"."+cls.__name__:cls for cls in
          (*_STAGE,r.Plan,r.Identify,r.Probe,transport.Access,m.Plan,Prepare,rf.Order)}


def _convert(value, schema, reading):
    """Canonical JSON from a closed set of local schemas. No dynamic imports."""
    if get_origin(schema) is UnionType:
        inner,empty = get_args(schema)
        _require(empty is type(None))
        return None if value is None else _convert(value,inner,reading)
    if is_dataclass(schema):
        spec = fields(schema)
        if reading:
            _require(type(value) is list and len(value) == len(spec))
            return schema(*(_convert(v,k.type,True) for k,v in zip(spec,value)))
        _require(type(value) is schema)
        return [_convert(getattr(value,k.name),k.type,False) for k in spec]
    if get_origin(schema) is tuple:
        _require(type(value) is (list if reading else tuple))
        args = get_args(schema)
        if args[-1] is Ellipsis:
            args = (args[0],)*len(value)
        _require(len(value) == len(args))
        items = [_convert(v,k,reading) for v,k in zip(value,args)]
        return tuple(items) if reading else items
    if schema is Path:
        if reading:
            _require(type(value) is str)
            return Path(value)
        _require(isinstance(value,Path))
        return str(value)
    if schema is bytes:
        _require(type(value) is (str if reading else bytes))
        return bytes.fromhex(value) if reading else value.hex()
    _require(schema in (str,int) and type(value) is schema)
    return value


def _dump(data):
    blob = json.dumps(data,separators=(",",":"),ensure_ascii=True).encode("ascii")
    _require(0 < len(blob) <= 65536)
    return blob


def _payload(request):
    cls = type(request)
    name = cls.__module__+"."+cls.__name__
    _require(_TYPES.get(name) is cls)
    return [name,_convert(request,cls,False)]


def fingerprint(request):
    return f.digest(b"F02-order-v1\0"+_dump(_payload(request)))


def _identity(req):
    if type(req) is Prepare:
        return req.session,req.session.usb,None
    if type(req) is r.Identify:
        return req,req.usb,None
    if type(req) is r.Probe:
        return req.session,req.session.usb,(req.board,pack("<IB",req.flags,req.crypt_count))
    if type(req) is rf.Order:
        return req.access.target,req.access.usb,None
    if type(req) is transport.Access:
        _require(req.kit is None or req.kit.target == req.plan.target)
        return req.plan.target,req.plan.usb,None
    if type(req) is r.Plan:
        return req.target,req.usb,None
    return req.kit.target,getattr(req,"usb",None),None


def _match(order,approval,session,seq,head,req,nonce):
    key = fingerprint(req)
    _require(type(order) is Order and type(approval) is Approval)
    _require(f._identifier(order.task_id,32) and f._identifier(approval.evidence,32)
             and f._identifier(nonce,32))
    _require(order == Order(order.task_id,session,seq,head,key))
    _require(approval == Approval(order.task_id,seq,head,key,nonce,approval.evidence))
    return _dump([_payload(req),_convert(order,Order,False),_convert(approval,Approval,False)])


class Authority:
    def __init__(self,data_path,anchor_path,session_id,custody_probe,authorize,*,create=False,
                 authorize_reflash=None,hold_reflash=None):
        _require((authorize_reflash is None and hold_reflash is None)
                 or (callable(authorize_reflash) and callable(hold_reflash)))
        self.authorize_reflash,self.hold_reflash = authorize_reflash,hold_reflash
        self.active_reflash = None
        self.paths = Path(data_path),Path(anchor_path)
        _require(f._identifier(session_id,32) and type(create) is bool)
        _require(callable(custody_probe) and callable(authorize))
        self.port = self.usb = self.passport = None
        self.session,self.probe,self.authorize = session_id,custody_probe,authorize
        self.create,self.live,self.busy = create,False,False
        self.header = b"F02AUTH1"+session_id

    def __enter__(self):
        _require(not hasattr(self,"stack"))
        self.thread = get_ident()
        self.stack = ExitStack()
        with self.stack as stack:
            for path in self.paths:
                _require(path.is_absolute() and path.resolve() == path and not path.is_symlink()
                         and path.parent.is_dir() and not str(path).startswith(("//","\\"))
                         and ":" not in path.name)
            _require(not self.paths[0].parent.samefile(self.paths[1].parent))
            mode = "x+b" if self.create else "r+b"
            self.anchor = stack.enter_context(self.paths[1].open(mode,buffering=0))
            _lock(self.anchor.fileno())
            self.data = stack.enter_context(self.paths[0].open(mode,buffering=0))
            _require(not self.paths[0].samefile(self.paths[1]))
            _lock(self.data.fileno())
            if self.create:
                _append(self.data,self.header)
                _append(self.anchor,f.digest(self.header))
            self._scan()
            self.stack = stack.pop_all()
            self.live = True
        return self

    def __exit__(self,*exc):
        self.live = False
        self.stack.close()

    def _bind(self,target,usb=None,passport=None):
        _require(type(target) in (st.Target,r.Identify) and target.custody == self.session)
        if type(target) is st.Target:
            _require(f._identifier(target.board,6) and type(target.protection) is bytes
                     and len(target.protection) == 5 and target.capacity == f.SIZE)
            passport = target.board,target.protection
        else:
            usb = target.usb
        if usb is not None or self.usb is not None:
            r._port(target.port,usb or self.usb)
        else:
            _require(type(target.port) is bytes and target.port != b"COM5"
                     and re.fullmatch(rb"COM[1-9][0-9]{0,2}",target.port))
        _require(self.port in (None,target.port))
        self.port = target.port
        if usb is not None:
            _require(self.usb in (None,usb))
            self.usb = usb
        if passport is not None:
            _require(self.passport in (None,passport))
            self.passport = passport

    def custody(self,target):
        if not self.live or self.thread != get_ident():
            return False
        try:
            self._bind(target)
            _require(self.probe(target) is True)
            return True
        except Exception:
            self.live = False
            return False

    def held(self,order):
        """A reloaded receipt never opens a write window."""
        if (not self.live or self.busy or self.thread != get_ident()
                or self.active_reflash is None or type(order) is not rf.Order):
            return False
        try:
            _require(self.active_reflash == fingerprint(order))
            _require(self.custody(order.access.target) and self.hold_reflash(order) is True)
            return True
        except Exception:
            self.live = False
            return False

    @staticmethod
    def _keys(req,nonce):
        keys = [("nonce",nonce)]
        if type(req) in _STAGE:
            _require(bool(req.command) or (type(req) is st.ServiceRequest
                     and req.phase == "enter-service" and f._identifier(req.entry_nonce,32)))
            keys.append(("command",req.command or req.entry_nonce))
        elif type(req) is rf.Order:
            _require(f._identifier(req.decision,32) and req.stub == transport.STUB_SHA256)
            keys.append(("reflash",req.decision))
        elif type(req) is Prepare:
            keys.append(("initial-rom",req.session.custody))
        elif type(req) is m.Plan:
            keys.append(("mode",req.release or req.head))
        return keys

    def _remember(self,req,order,approval):
        if type(req) is Prepare:
            _require(not self.receipts)
        self._bind(*_identity(req))
        keys = self._keys(req,approval.nonce)
        keys.extend([("order",order.task_id),("approval",approval.evidence)])
        if type(req) in _STAGE:
            result = st.Receipt(req,order.sequence)
        else:
            result = r.Permit(req,approval.nonce,order.sequence)
        _require(not self.used.intersection(keys))
        self.used.update(keys)
        self.receipts.append(result)
        return result

    def _scan(self,expected=None):
        self.live = False
        for path,stream in zip(self.paths,(self.data,self.anchor)):
            stat = path.stat()
            _require(stat.st_nlink == 1 and os.path.samestat(stat,os.fstat(stream.fileno())))
            stream.seek(0)
        self.head = f.digest(self.header)
        _require(self.data.read(len(self.header)) == self.header and self.anchor.read(32) == self.head)
        self.used,self.receipts = set(),[]

        while prefix := self.data.read(4):
            size = int.from_bytes(prefix,"little")
            _require(len(prefix) == 4 and 0 < size <= 65536)
            blob = self.data.read(size)
            new = f.digest(self.head+prefix+blob)
            _require(len(blob) == size and self.anchor.read(32) == new)
            (name,content),raw_order,raw_approval = json.loads(blob)
            _require(name in _TYPES)
            req = _convert(content,_TYPES[name],True)
            order = _convert(raw_order,Order,True)
            approval = _convert(raw_approval,Approval,True)
            _require(blob == _match(order,approval,self.session,len(self.receipts)+1,
                                    self.head,req,approval.nonce))
            self._remember(req,order,approval)
            self.head = new
        _require(not self.anchor.read(1) and expected in (None,self.head))
        self.live = True

    def reread(self,sequence):
        _require(self.live and not self.busy and self.thread == get_ident())
        self._scan(self.head)
        _require(type(sequence) is int and 0 < sequence <= len(self.receipts))
        return self.receipts[sequence-1]

    def consume(self,request,nonce=None):
        _require(self.live and not self.busy and self.thread == get_ident())
        self.busy = True
        self.active_reflash = None
        try:
            self._scan(self.head)
            if type(request) is Prepare:
                _require(not self.receipts)
            original = fingerprint(request)
            if type(request) in _STAGE:
                _require(nonce is None)
                nonce = token_bytes(32)
            _require(f._identifier(nonce,32))
            _require(not self.used.intersection(self._keys(request,nonce)))
            target,usb,passport = _identity(request)
            self._bind(target,usb,passport)
            _require(self.custody(target))
            seq,head = len(self.receipts)+1,self.head
            if type(request) is rf.Order:
                _require(self.authorize_reflash is not None and self.hold_reflash(request) is True)
                decision = self.authorize_reflash(request,seq,head,nonce)
            else:
                decision = self.authorize(request,seq,head,nonce)
            _require(type(decision) is tuple and len(decision) == 2 and self.live)
            order,approval = decision
            _require(original == fingerprint(request))
            blob = _match(order,approval,self.session,seq,head,request,nonce)
            self._scan(head)
            self._remember(request,order,approval)
            _require(self.custody(target))
            self.live = False
            record = pack("<I",len(blob))+blob
            expected = f.digest(head+record)
            _append(self.data,record)
            _append(self.anchor,expected)
            self._scan(expected)
            _require(self.custody(target))
            if type(request) is rf.Order:
                _require(self.hold_reflash(request) is True)
                self.active_reflash = original
            return self.receipts[-1]
        except BaseException:
            self.live = False
            raise
        finally:
            self.busy = False


def decision_bytes(decision):
    """Canonical protected record for an independently supplied decision."""
    _require(type(decision) in (Order,Approval))
    return _dump([type(decision).__name__,_convert(decision,type(decision),False)])


def _decision(path,cls):
    _require(path.resolve() == path and not path.is_symlink())
    with path.open("rb") as stream:
        info = os.fstat(stream.fileno())
        _require(info.st_nlink == 1 and os.path.samestat(path.stat(),info))
        record = stream.read(2049)
        _require(0 < len(record) <= 2048)
        tag,content = json.loads(record)
        _require(tag == cls.__name__)
        decision = _convert(content,cls,True)
        _require(record == decision_bytes(decision))
        return decision


class FileDecisions:
    """Explicit local rendezvous with separate trusted writers.

    Provision private outbox, assignment and lead-confirmation directories.
    Their OS access control and source authentication are external. The PC
    writes only a challenge. notify(path) must arrange review within the
    service deadline. Its return value grants nothing. On return the two
    protected files with the same basename must already be complete, in
    decision_bytes(Order(...)) and decision_bytes(Approval(...)) format.
    A missing file, stale answer or partial record stops the attempt.
    """
    def __init__(self,outbox,orders,approvals,session_id,notify):
        _require(f._identifier(session_id,32) and callable(notify))
        self.session,self.notify = session_id,notify
        self.folders = tuple(map(Path,(outbox,orders,approvals)))
        for i,path in enumerate(self.folders):
            _require(path.is_absolute() and path.is_dir() and path.resolve() == path
                     and not path.is_symlink() and not str(path).startswith(("//","\\")))
            _require(all(not path.samefile(other) and path not in other.parents
                         and other not in path.parents for other in self.folders[:i]))
        self.pinned = tuple(path.stat() for path in self.folders)

    def _check(self):
        for path,stat in zip(self.folders,self.pinned):
            _require(path.resolve() == path and os.path.samestat(stat,path.stat()))

    def __call__(self,request,sequence,head,nonce):
        _require(f._identifier(nonce,32) and f._identifier(head,32)
                 and type(sequence) is int and 0 < sequence < 2**64)
        self._check()
        name = nonce.hex()+".json"
        challenge,order,approval = (path/name for path in self.folders)
        _require(not order.exists() and not approval.exists())
        content = _dump(dict(protocol="F02-challenge-v1",session_id=self.session.hex(),
                             sequence=sequence,head=head.hex(),nonce=nonce.hex(),
                             request_sha256=fingerprint(request).hex(),request=_payload(request)))
        with challenge.open("x+b",buffering=0) as stream:
            _append(stream,content)
        self.notify(challenge)
        self._check()
        with challenge.open("rb") as stream:
            _require(stream.read(len(content)+1) == content)
        decisions = _decision(order,Order),_decision(approval,Approval)
        _match(*decisions,self.session,sequence,head,request,nonce)
        return decisions
