"""Explicit F02 stages for a trusted, already validated six-image kit.

The caller opens f1_authority.Authority, owns physical custody across all
transitions, and supplies an independent stopped-mode probe. No default
device, grants, automatic phase loop, repair, retry or key material.

With a new Runner context call identify(), backup(), then step(expected_row)
once per decision. Use start(grant) only at P3. On reopening an interrupted
installation prepare ROM independently, call identify(), resume(), then
reconcile() if pending. After RELEASE only outcome() is permitted. Closing
a transport does not reset the equipment. Never infer permission to reset,
resume or reinstall from a row. Store all paths privately outside source
control; protect the anchor directory and the authority ledger separately.
"""
from contextlib import contextmanager, ExitStack
import os
from pathlib import Path
from secrets import token_bytes
from struct import pack, unpack
from threading import get_ident

import f1_install as f
from f1_journal import _append, _require
import f1_modes as modes
import f1_readback as readback
import f1_stage as stage
import f1_start as first
import f1_transport as transport
import f1_wire as wire


class Runner:
    def __init__(self, plan, kit, images, owner, stopped, data, anchor, *,
                 wiring, service_preamble, boot_preamble, create=False, stub_baud=115200):
        _require(type(create) is bool and type(plan) is readback.Plan and type(kit) is stage.Kit)

        self.stub_baud = transport._baud(stub_baud)
        manifest = f.inventory(kit.number,kit.target.board,images)
        self.plan,self.kit,self.owner,self.stopped = plan,kit,owner,stopped
        self.wiring,self.service_preamble,self.boot_preamble = wiring,service_preamble,boot_preamble
        for preamble in (service_preamble,boot_preamble):
            modes._validate(modes.Plan(kit,plan.usb,wiring,kit.manifest,preamble=preamble))
        data,anchor = Path(data),Path(anchor)
        self.proof = anchor.with_name(anchor.name+".backup")
        paths = [data,anchor,self.proof,plan.destination,
                 data.with_name(data.name+".pass1"),data.with_name(data.name+".pass2")]
        _require(all(isinstance(p,Path) and p.is_absolute() and ".." not in p.parts
                     and not str(p).startswith(("//","\\\\")) and ":" not in p.name for p in paths))
        _require(len(set(paths)) == len(paths) and anchor.parent not in (data.parent,plan.destination.parent))
        _require(all(p.resolve()==p and p.parent.is_dir() and not p.is_symlink() for p in paths))
        _require(not anchor.parent.samefile(data.parent)
                 and not anchor.parent.samefile(plan.destination.parent))
        _require(callable(stopped))
        self.store = wire.WireBoot(data,anchor,manifest,images,create=create)
        transport._validate(plan,kit,self.store)
        self.new = create
        self.state = "new"
        self.link = None

    def __enter__(self):
        _require(self.state == "new")
        self.state = "failed"
        self.thread = get_ident()
        self.store.__enter__()
        self.state = "released" if self.store.checkpoint.release else "initial"
        return self

    def __exit__(self,*exc):
        self.state = "closed"
        try:
            self._disconnect()
        finally:
            self.store.__exit__(*exc)

    @contextmanager
    def _action(self, expected, success):
        _require(self.state == expected and self.thread == get_ident())
        self.state = "failed"
        yield
        self.state = success

    def _held(self, target):
        return (target == self.kit.target and self.owner.custody(target) is True
                and self.stopped(target) is True)

    def _memory(self):
        _require(self._held(self.kit.target))
        if self.link is None:
            options = {"stub_baud":921600} if self.stub_baud==921600 else {}
            ctx = transport.session(self.plan,self.owner,self._held,store=self.store,kit=self.kit,**options)
            self.memory = ctx.__enter__()
            self.link = ctx
        return self.memory

    def _disconnect(self):
        if self.link is not None:
            ctx,self.link = self.link,None
            ctx.__exit__(None,None,None)

    def identify(self):
        """Read the passport separately and compare with the bound target."""
        with self._action("initial","identified"):
            p,t = self.plan,self.kit.target
            _require(self._held(t))
            result = readback.identify(readback.Identify(t.port,p.usb,p.approval,p.preparation,t.custody),
                                       self.owner)
            flags,count = unpack("<IB",t.protection)
            _require(type(result) is readback.Passport and result == readback.Passport(
                t.board,flags,count,p.jedec,"32MB") and self._held(t))
            return result

    def _backup_request(self, nonce):
        p = self.plan
        # Bind the receipt to this installation, private paths and original
        # readback plan. Store only digests in the approval journal.
        info = (p.usb.instance,p.usb.driver,str(p.destination),*(str(x) for x in self.store.paths))
        digest = f.digest(b"\0".join(x.encode("utf-8") for x in info))
        header = b"H"+pack("<I",len(self.store.manifest))+self.store.manifest
        head = f.digest(bytes(32)+header)
        return stage.ServiceRequest(self.kit,"backup-v1",head,self.kit.original,
            b"backup-v1\0"+digest+pack("<I",p.jedec)+p.approval+p.preparation+p.jedec_approval
            +transport.STUB_SHA256,(),nonce)

    @staticmethod
    def _read_file(path,size):
        _require(path.resolve() == path and not path.is_symlink())
        with path.open("rb") as stream:
            info = os.fstat(stream.fileno())
            data = stream.read(size+1)
            _require(info.st_nlink == 1 and os.path.samestat(info,path.stat()))
        _require(len(data) == size)
        return data

    def _saved(self):
        data = self._read_file(self.plan.destination,f.SIZE)
        _require(len(data) == f.SIZE and f.digest(data) == self.kit.original == f.BLANK_HASH)
        return data

    def _original(self):
        proof = self._read_file(self.proof,40)
        _require(len(proof) == 40)
        seq,nonce = unpack("<Q32s",proof)
        _require(seq > 0 and f._identifier(nonce,32))
        receipt = self.owner.reread(seq)
        _require(type(receipt) is stage.Receipt and receipt == stage.Receipt(
            self._backup_request(nonce),seq))
        return self._saved()

    def backup(self):
        """Retain a matching full read even when the device proves nonblank."""
        return self._backup(False)

    def recover_backup(self):
        """After reopening and re-identifying, explicitly restart both reads."""
        return self._backup(True)

    def _pristine(self):
        store = self.store
        store._load()
        _require(store.checkpoint == store.initial and store._data.tell()==307
                 and store._anchor.tell()==32 and store._pending is None
                 and store._next is None and store.pair is None and not store._live)
        for path in (self.plan.destination,self.proof,*store._paths()):
            try:
                path.lstat()
            except FileNotFoundError:
                continue
            _require(False)

    def _backup(self,recover):
        with self._action("identified","ready"):
            _require(self.new is not recover and self.store.checkpoint == self.store.initial)
            if recover:
                self._pristine()
            readback._validate(self.plan)
            memory = self._memory()
            before = stage._read(memory,self.kit)["flash"]
            after = stage._read(memory,self.kit)["flash"]
            _require(before is not after and before == after)
            if recover:
                self._pristine()
            with self.plan.destination.open("x+b",buffering=0) as dest:
                _append(dest,before)
            _require(self._saved() == before and self._held(self.kit.target))
            req = self._backup_request(token_bytes(32))
            _require(self.store._head == req.journal_head)
            receipt = self.owner.consume(req)
            _require(type(receipt) is stage.Receipt and receipt.request == req
                     and type(receipt.sequence) is int and 0 < receipt.sequence < 2**64
                     and self.owner.reread(receipt.sequence) == receipt)
            with self.proof.open("x+b",buffering=0) as proof:
                _append(proof,pack("<Q32s",receipt.sequence,req.entry_nonce))
            _require(self._original() == before)
            return self.kit.original

    def _validate_installation(self):
        original = self._original()
        store = self.store
        store._load()
        if store.checkpoint.phase != "P3":
            stage._validate(store,self.kit,original)
        else:
            # stage._validate covers only the executable rows through P2.
            # P3 has a distinct start-only contract and no pending mutation.
            row = store.checkpoint
            transport._validate(self.plan,self.kit,store)
            _require(store._next is None and not row.issued and row.release is None
                     and row.board == self.kit.target.board and row.number == self.kit.number
                     and row.manifest == self.kit.manifest == f.digest(store.manifest)
                     and store.manifest == f.inventory(row.number,row.board,store.images)
                     and store.pair and f.digest(store.pair) == row.plan)
        return original

    def resume(self):
        """Check preserved evidence without issuing or repeating an operation."""
        with self._action("identified","ready"):
            _require(not self.new)
            self._validate_installation()
            return self.store.checkpoint.phase

    def reconcile(self):
        with self._action("ready","ready"):
            _require(self.store._next is not None)
            original = self._original()
            return stage.reconcile(self.store,self._memory(),self.kit,original)

    def step(self, expected, *, clock=wire.now_us):
        """Run exactly one explicit row; Q and the matching S form one row."""
        with self._action("ready","ready"):
            store = self.store
            original = self._original()
            stage._validate(store,self.kit,original)
            _require(type(expected) is str and store._next is None and expected == store.checkpoint.phase)
            if expected in (*f.PREFIX[:-1],"P1","P2"):
                return stage.execute(store,self._memory(),self.owner,self.kit,original)
            _require(expected in ("S0",*f.PAIR,"S3","S4"))
            with ExitStack() as stack:
                link = wire.ServiceLink(_Handoff(self,stack),clock)
                return stage.service_step(store,_Reader(self),link,self.owner,self.kit,original)

    def _survey(self):
        """The empty-volume projection is valid only after a full P3 comparison."""
        obs = stage._read(self._memory(),self.kit)
        row,_ = self.store._observe(obs)
        _require(row == "P3")
        flash = obs["flash"]
        pair = b"".join(flash[f.PROTECTED+n*f.PAGE:f.PROTECTED+(n+1)*f.PAGE]
                        for n in (70,102))
        _require(pair == self.store.pair and f._matches("P3",flash,self.store.images,pair))
        projection = first.empty_projection(pair)
        return first.Pass(obs,projection,f.digest(projection))

    def start(self, grant, *, clock=wire.now_us):
        """One authorized RELEASE. The mode request binds the later durable D head."""
        with self._action("ready","released"):
            store = self.store
            self._validate_installation()
            _require(store.checkpoint.phase == "P3" and store._next is None and store.pair)
            _require(type(grant) is first.Grant and type(grant.trial) is int
                     and 0 < grant.trial < 2**64 and type(grant.mode) is int
                     and type(grant.boot) is int and grant == first.Grant(grant.trial,
                         self.kit.target.board,store.pair[64:88],f.digest(store.images[1]),0,1))
            a,b = self._survey(),self._survey()
            _require(a.observation["flash"] == b.observation["flash"] and a.digest == b.digest)
            command = pack("<Q6s24s32sBB",grant.trial,grant.board,grant.instance,
                           grant.working,grant.mode,grant.boot)+a.digest
            head = store._head
            stage._approve(self.owner,stage.ServiceRequest(self.kit,"release-v1",head,
                f.digest(a.observation["flash"]),command,(),token_bytes(32)))
            store._load()
            _require(store._head == head and self._held(self.kit.target))
            store.release(grant,a,b)
            with ExitStack() as stack:
                return store.run(_Handoff(self,stack),clock)

    def outcome(self):
        _require(self.state == "released" and self.thread == get_ident())
        return self.store.outcome()


class _Reader:
    def __init__(self,runner):
        self.runner = runner

    def read(self):
        return self.runner._memory().read()


class _Handoff:
    def __init__(self,runner,stack):
        self.runner,self.stack = runner,stack

    def _open(self,release,preamble):
        r = self.runner
        _require(r._held(r.kit.target))
        r._disconnect()
        plan = modes.Plan(r.kit,r.plan.usb,r.wiring,r.store._head,release,preamble)
        self.channel = self.stack.enter_context(modes.Modes(plan,r.owner))
        return self.channel

    def enter_service(self,kit):
        _require(kit == self.runner.kit)
        return self._open(b"",self.runner.service_preamble).enter_service(kit)

    def hold(self):
        return self.channel.hold()

    def boot(self,release):
        _require(release and release == self.runner.store.checkpoint.release)
        return self._open(release,self.runner.boot_preamble).boot(release)
