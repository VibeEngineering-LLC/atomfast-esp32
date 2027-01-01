"""In-memory F02 installation. No hardware access or filesystem writes."""
from contextlib import contextmanager
from dataclasses import replace
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import f1_authority as authority
from test_f1_transport import Fake
import f1_install as f
import f1_journal as log
import f1_runner as runner
import f1_readback as readback
import f1_stage as stage
import f1_start as start
import test_f1_stage as stages
import test_f1_wire as wire


real_session = runner.transport.session
real_identify = readback.identify

class Owner:
    def __init__(self):
        self.spent = []
        self.deny = None

    def custody(self,target):
        return True

    def consume(self,request,nonce=None):
        if getattr(request,"phase",None) == self.deny and self.deny is not None:
            return None
        n = len(self.spent)+1
        receipt = stage.Receipt(request,n) if nonce is None else readback.Permit(request,nonce,n)
        self.spent.append(receipt)
        return receipt

    def reread(self,n):
        return self.spent[n-1]


class File(BytesIO):
    def __init__(self,num):
        super().__init__()
        self.num = num

    def fileno(self):
        return self.num

    def close(self):
        pass


class Scenario(unittest.TestCase):
    images = stages.Staging.images
    target = stage.Target(b"BOARD1",b"COM91",bytes(5),f.SIZE,b"C"*32)
    kit = stage.Kit(target,9,f.digest(stages.Staging.manifest),f.BLANK_HASH,b"A"*32,b"R"*32,b"S"*32)
    base = Path.cwd()
    plan = readback.Plan(target,readback.Usb(r"USB\VID_10C4&PID_EA60\SYNTH",r"\Device\Fake91"),
                         0x1940ef,base/"fake-backup",b"I"*32,b"P"*32,b"J"*32)

    def setUp(self):
        self.owner = Owner()
        self.memory = stages.Memory(self.target,stages.Staging.original)
        self.memory.in_service = False
        self.mock_service = stages.Service(self.memory)
        self.service = wire.ServicePort(self.mock_service)
        self.boot = wire.BootPort()
        self.attached = False
        self.files = {}
        def op(path,mode="r",**kw):
            if "x" in mode:
                if path in self.files:
                    raise FileExistsError()
                self.files[path] = File(len(self.files)+1)
            if path not in self.files:
                raise FileNotFoundError()
            self.files[path].seek(0)
            return self.files[path]
        def stat(fd):
            return SimpleNamespace(st_ino=fd,st_dev=1,st_nlink=1)
        @contextmanager
        def session(plan,owner,stopped,*,store,kit):
            self.assertFalse(self.attached or self.memory.in_service)
            self.assertTrue(stopped(self.target))
            self.attached = True
            try:
                yield self.memory
            finally:
                self.attached = False
        @contextmanager
        def modes(plan,owner):
            self.assertFalse(self.attached)
            readback._consume(owner,plan)
            yield self.boot if plan.release else self.service
        self.enterContext(patch.object(Path,"open",op))
        self.enterContext(patch.object(Path,"resolve",lambda path:path))
        self.enterContext(patch.object(Path,"is_dir",lambda path:True))
        self.enterContext(patch.object(Path,"is_symlink",lambda path:False))
        self.enterContext(patch.object(Path,"stat",lambda p:stat(self.files[p].num)))
        def lstat(p):
            if p not in self.files:
                raise FileNotFoundError()
            return stat(self.files[p].num)
        self.enterContext(patch.object(Path,"lstat",lstat))
        self.enterContext(patch.object(Path,"samefile",lambda a,b:a==b))
        self.enterContext(patch.object(log.os,"fstat",stat))
        self.enterContext(patch.object(log.os,"fsync"))
        self.enterContext(patch.object(log,"_lock"))
        self.enterContext(patch.object(readback,"_validate",return_value="COM91"))
        self.identity = self.enterContext(patch.object(readback,"identify",return_value=readback.Passport(
            self.target.board,0,0,self.plan.jedec,"32MB")))
        self.enterContext(patch.object(runner.transport,"session",session))
        self.enterContext(patch.object(runner.modes,"Modes",modes))

    def case(self,create=True,**options):
        return runner.Runner(self.plan,self.kit,self.images,self.owner,lambda t:not self.memory.in_service,
                             self.base/"fake-log",self.base/"protected"/"fake-anchor",
                             wiring=b"W"*32,service_preamble=b"",boot_preamble=b"",create=create,**options)

    def test_stub_speed(self):
        with self.assertRaises(log.Stop):
            self.case(stub_baud=460800)
        with patch.object(runner.transport,"session") as session:
            with self.case(stub_baud=921600) as job:
                job._memory()
                self.assertEqual(session.call_args.kwargs["stub_baud"],921600)

    def test_full(self):
        # Real ledgers and transport. Only the OS, probe and board are simulated.
        def approve(request,n,head,nonce):
            key = authority.fingerprint(request)
            task = f.digest(b"synthetic-task"+nonce)
            return (authority.Order(task,self.target.custody,n,head,key),
                    authority.Approval(task,n,head,key,nonce,f.digest(b"synthetic-evidence"+nonce)))
        self.enterContext(patch.object(authority,"_lock"))
        self.owner = self.enterContext(authority.Authority(self.base/"auth",
            self.base/"protected"/"auth-anchor",self.target.custody,lambda t:True,approve,create=True))
        fake = Fake(self.memory.flash)
        fake.data = self.memory.flash
        @contextmanager
        def rom(port,usb):
            self.assertFalse(self.attached or self.memory.in_service)
            self.attached = True
            fake.IS_STUB = False
            try:
                yield fake,{0x19:"32MB"}
            finally:
                self.attached = False
        self.enterContext(patch.object(runner.transport,"session",real_session))
        self.enterContext(patch.object(readback,"identify",real_identify))
        self.enterContext(patch.object(readback,"_rom",rom))
        self.enterContext(patch.object(readback,"_usb_matches",return_value=True))
        self.enterContext(patch.object(runner.transport,"_pinned",return_value=object()))
        with self.case() as run:
            run.identify()
            self.assertEqual(run.backup(),f.BLANK_HASH)
            for phase,destination in zip(f.PREFIX,f.PREFIX[1:]):
                self.assertEqual(run.step(phase),destination)
            for phase,destination in (("S0","Q0"),("Q0","S3"),("S3","S4"),("S4","P1")):
                self.assertEqual(run.step(phase,clock=self.service.now),destination)
            self.assertEqual(run.step("P1"),"P2")
            self.assertEqual(run.step("P2"),"P3")
            grant = start.Grant(11,self.target.board,self.mock_service.pair[64:88],f.digest(self.images[1]),0,1)
            self.assertEqual(run.start(grant,clock=self.boot.now),"W3")
            self.assertTrue(run.store.host_ack_complete)
        self.assertEqual(sum(w[0] in ("begin","erase") for w in fake.writes),7)
        self.assertFalse(self.attached)
        with self.case(False) as run:
            self.assertEqual(run.outcome(),"W3")
            with self.assertRaises(log.Stop):
                run.start(grant,clock=self.boot.now)

    def test_recover_interrupted_backup(self):
        with self.case() as run:
            run.identify()
            with patch.object(stage,"_read",side_effect=[{"flash":bytes(f.SIZE)},OSError()]),self.assertRaises(OSError):
                run.backup()
            with self.assertRaises(log.Stop):
                run.recover_backup()
        prior = {k:v.getvalue() for k,v in self.files.items()}
        with self.case(False) as run:
            with self.assertRaises(log.Stop):
                run.recover_backup()
            run.identify()
            self.assertEqual(run.recover_backup(),f.BLANK_HASH)
            self.assertEqual(run.state,"ready")
        self.assertEqual(self.identity.call_count,2)
        self.assertTrue(all(self.files[k].getvalue()==v for k,v in prior.items()))
        self.assertFalse(self.memory.writes)

    def test_recover_refuses_command_marker(self):
        with self.case() as run:
            run.store.reserve(stage._read(self.memory,self.kit),b"R"*32)
        with self.case(False) as run:
            run.identify()
            with self.assertRaises(log.Stop):
                run.recover_backup()
            self.assertFalse(self.attached)
        self.assertFalse(self.memory.writes)

    def test_recover_refuses_residue(self):
        def missing():
            raise FileNotFoundError()
        with self.case() as run:
            run.identify()
            with self.assertRaises(log.Stop):
                run.recover_backup()
        for path in (self.plan.destination,run.proof,*run.store._paths()):
            with self.case(False) as current:
                current.identify()
                with patch.object(Path,"lstat",lambda p:object() if p==path else missing()),self.assertRaises(log.Stop):
                    current.recover_backup()
                self.assertFalse(self.attached)

    def test_no_backup_no_command(self):
        with self.case() as run, self.assertRaises(log.Stop):
            run.step("P0.0")
        self.assertFalse(self.memory.writes)

    def test_wrong_device(self):
        self.identity.return_value = replace(self.identity.return_value,board=b"OTHER1")
        with self.case() as run, self.assertRaises(log.Stop):
            run.identify()
        self.assertFalse(self.attached)

    def test_existing_backup_cannot_be_silently_replaced(self):
        with self.case() as run:
            run.identify()
            run.backup()
            self.files[self.plan.destination].seek(0)
            self.files[self.plan.destination].write(b"X")
            with self.assertRaises(log.Stop):
                run.step("P0.0")
        self.assertFalse(self.memory.writes)

    def test_reopen_and_reconcile_only(self):
        with self.case() as run:
            run.identify()
            run.backup()
            self.memory.fault="lost"
            with self.assertRaises(OSError):
                run.step("P0.0")
        with self.case(False) as run:
            run.identify()
            run.resume()
            self.assertEqual(run.reconcile(),"P0.1")
        self.assertEqual(len(self.memory.writes),1)

    def test_nonblank_saved_but_writes_forbidden(self):
        self.memory.flash[-1] = 1
        with self.case() as run:
            run.identify()
            with self.assertRaises(log.Stop):
                run.backup()
        self.assertEqual(self.files[self.plan.destination].getvalue()[-1],1)
        self.assertFalse(self.memory.writes)

    def test_an_untrusted_directory_alias_is_rejected(self):
        with patch.object(Path,"samefile",return_value=True), self.assertRaises(log.Stop):
            self.case()
        self.assertFalse(self.files)

    def test_stop_before_unconfirmed_backup(self):
        self.owner.deny = "backup-v1"
        with self.case() as run:
            run.identify()
            with self.assertRaises(log.Stop):
                run.backup()
            with self.assertRaises(log.Stop):
                run.step("P0.0")
        self.assertFalse(self.memory.writes)

    def test_resume_requires_saved_receipt(self):
        with self.case() as run:
            run.identify()
            run.backup()
        self.owner.spent[0] = replace(self.owner.spent[0],sequence=99)
        with self.case(False) as run:
            run.identify()
            with self.assertRaises(log.Stop):
                run.resume()
        self.assertFalse(self.memory.writes)

    def test_custody_loss_blocks_next_step(self):
        with self.case() as run:
            run.identify()
            run.backup()
            self.owner.custody = lambda target:False
            with self.assertRaises(log.Stop):
                run.step("P0.0")
        self.assertFalse(self.memory.writes)

    def test_reject_backup_with_another_link(self):
        with self.case() as run:
            run.identify()
            run.backup()
            fd = self.files[self.plan.destination].num
            stat = log.os.fstat
            def extra_link(n):
                info = stat(n)
                if n == fd:
                    info.st_nlink = 2
                return info
            with patch.object(log.os,"fstat",extra_link),self.assertRaises(log.Stop):
                run.step("P0.0")
        self.assertFalse(self.memory.writes)
