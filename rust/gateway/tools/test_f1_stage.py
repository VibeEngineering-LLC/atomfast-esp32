"""F02 synthetic wired staging. Never discover or open serial devices."""
from dataclasses import replace
import os
from pathlib import Path
import unittest
from uuid import uuid4

import f1_install as f
import f1_journal as log
import f1_stage as stage


class Memory:
    def __init__(self, target, blank):
        self.target = target
        self.flash = bytearray(blank)
        self.writes = []
        self.fault = None
        self.in_service = False
        self.reads = 0

    def read(self):
        if self.in_service:
            raise AssertionError("concurrent ROM read")
        self.reads += 1
        return stage.Reading(self.target, bytes(self.flash), True, True, False, True)

    def compare_replace(self, request, replacement):
        if self.target != request.target or f.digest(self.flash) != request.snapshot:
            raise log.Stop("changed target")
        self.writes.append((request.address, len(replacement)))
        n = len(replacement)//2 if self.fault == "cut" else len(replacement)
        self.flash[request.address:request.address+n] = replacement[:n]
        if self.fault == "extra":
            self.flash[-1] = 0
        if self.fault in ("cut","lost"):
            raise OSError("simulated interruption")


class Authority:
    """Synthetic protected approval ledger. No default grant."""
    def __init__(self, kit):
        self.kit = kit
        self.allowed = []
        self.spent = []

    def consume(self, request):
        if not self.allowed or request.kit != self.kit:
            return None
        phase = self.allowed.pop(0)
        if request.phase != phase or request in self.spent:
            return None
        self.spent.append(request)
        return stage.Receipt(request, len(self.spent))

    def reread(self, sequence):
        return stage.Receipt(self.spent[sequence-1],sequence)


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "set F1_TEST_ROOT for retained test files")
class Staging(unittest.TestCase):
    board = b"BOARD1"
    images = (b"S1",b"work",b"service",b"N"*0x6000,b"test",b"working")
    manifest = f.inventory(9,board,images)
    original = b"\xff"*f.SIZE

    def setUp(self):
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        (root/"trusted").mkdir(parents=True)
        self.args = root/"data", root/"trusted"/"anchor", self.manifest, self.images
        self.store = self.enterContext(log.Store(*self.args,create=True))
        self.target = stage.Target(self.board,b"synthetic",b"isolation",f.SIZE,b"C"*32)
        self.kit = stage.Kit(self.target,9,f.digest(self.manifest),f.digest(self.original),
                             b"A"*32,b"R"*32,b"S"*32)
        self.memory = Memory(self.target,self.original)
        self.owner = Authority(self.kit)

    def run_step(self):
        return stage.execute(self.store,self.memory,self.owner,self.kit,self.original)

    def test_missing_evidence(self):
        for kit in (replace(self.kit, recovery=b""),replace(self.kit, manifest=b"M"*32),
                    replace(self.kit, approval=b""),replace(self.kit, signatures=b"S"*31)):
            with self.assertRaises(log.Stop):
                stage.execute(self.store,self.memory,self.owner,kit,self.original)
        with self.assertRaises(log.Stop):
            stage.execute(self.store,self.memory,self.owner,self.kit,b"")
        self.memory.target = replace(self.target,board=b"BOARD2")
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(self.memory.writes,[])

    def test_no_rights_or_forged_scope(self):
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(self.memory.writes,[])
        self.assertFalse(self.store.checkpoint.issued)
        stage.reconcile(self.store,self.memory,self.kit,self.original)
        self.owner.allowed.append("P0.0")
        self.owner.reread = lambda seq: stage.Receipt(replace(self.owner.spent[-1],address=0),seq)
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(self.memory.writes,[])

    def test_interrupted_and_lost_reply(self):
        self.owner.allowed.extend(("P0.0","P0.1"))
        self.memory.fault = "lost"
        with self.assertRaises(OSError):
            self.run_step()
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(stage.reconcile(self.store,self.memory,self.kit,self.original),"P0.1")
        self.assertEqual(len(self.memory.writes),1)
        self.memory.fault = "cut"
        with self.assertRaises(OSError):
            self.run_step()
        with self.assertRaises(log.Stop):
            stage.reconcile(self.store,self.memory,self.kit,self.original)
        self.assertEqual(len(self.memory.writes),2)

    def test_changed_after_approval(self):
        self.owner.allowed.append("P0.0")
        consume = self.owner.consume
        def change_target(request):
            self.memory.target = replace(self.target,port=b"another")
            return consume(request)
        self.owner.consume = change_target
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(self.memory.writes,[])

    def test_changed_outside_operation(self):
        self.owner.allowed.append("P0.0")
        self.memory.fault = "extra"
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertTrue(self.store.checkpoint.issued)
        self.assertEqual(self.memory.writes,[(0x8000,2)])

    def test_full_path(self):
        self.owner.allowed.extend((*f.PREFIX[:-1],"P1","P2"))
        for i in range(5):
            self.assertEqual(self.run_step(),f.PREFIX[i+1])
        self.assertEqual(self.memory.writes,[(0x8000,2),(0x40000,4),(0x540000,7),
                                              (0x9000,0x6000),(0,4)])
        with self.assertRaises(log.Stop):
            self.run_step()
        # Separate service-application fixture from S0 to P1.
        pair = f.identity(self.board,b"I"*24,b"C"*24,b"M"*16)
        flash = self.memory.flash
        for i, phase in enumerate(("Q0","S3","S4","P1")):
            obs = self.memory.read().observation()
            self.store.reserve(obs,bytes([i+1])*32)
            cmd = self.store.issue(obs)
            while cmd.startswith((b"bind-v1",b"pair-v1")):
                tail = bytes([0,5,3 if i>=2 else 0,int(i==3)])
                self.store.confirm(obs,cmd[:200]+tail+bytes(52))
                cmd = self.store.issue(obs)
            answer = b""
            if i == 0:
                answer = (cmd[:104]+f.digest(pair[:4096])+f.digest(pair[4096:])+cmd[168:200]
                          +bytes([0,5])+bytes(54)+pair)
            elif i == 1:
                for n, page in ((2,f.root(pair)),(70,pair[:4096]),(102,pair[4096:])):
                    at = f.PROTECTED + n*4096
                    flash[at:at+4096] = page
            elif i == 2:
                flash[0x10000:0x10020] = f.selection(f.digest(b"work"))
            else:
                flash[0x23000:0x23090] = f.acceptance(f.digest(b"work"))
            self.assertEqual(self.store.settle(self.memory.read().observation(),reply=answer),phase)
        self.assertEqual(self.run_step(),"P2")
        self.assertEqual(self.run_step(),"P3")
        self.assertEqual(self.memory.writes[-2:],[(0x540000,0x500000),(0,0x8000)])
        self.assertEqual(flash[:0x8000],b"working".ljust(0x8000,b"\xff"))
        with self.assertRaises(log.Stop):
            self.run_step()
        self.assertEqual(len(self.owner.spent),7)

class Service:
    """Synthetic UART half of the Rust bin/f1/mod.rs protocol."""
    def __init__(self, memory):
        self.memory = memory
        self.counter = 0
        self.commands = []
        self.pair = f.identity(memory.target.board,b"I"*24,b"C"*24,b"M"*16)
        self.bad = None

    def header(self, req):
        flash = self.memory.flash
        base = f.PROTECTED
        m = sum(1<<i for i,n in enumerate((70,102)) if flash[base+n*4096] != 255)
        v = 3 if flash[base+2*4096] != 255 else m.bit_count()
        resp = bytearray(req[:200]+bytes(56))
        resp[64:70] = self.memory.target.board
        resp[70] = m
        resp[168:200] = log._media(flash)
        resp[201:205] = bytes((5,v,int(flash[0x10000]!=255),int(flash[0x23000]!=255)))
        return resp

    def start(self, kit):
        self.memory.in_service = True
        self.counter += 1
        packet = self.header(b"hello-v1".ljust(256,b"\0"))
        packet[32:64] = bytes([self.counter])*32
        for i in range(2):
            if packet[70] & 1<<i:
                packet[104+32*i:136+32*i] = f.digest(self.pair[i*4096:(i+1)*4096])
        if self.bad == "hello":
            packet[168] ^= 1
        return bytes(packet)

    def exchange(self, packet):
        assert self.memory.in_service and type(packet) is bytes
        name = packet[:16].rstrip(b"\0")
        self.commands.append(name)
        flash = self.memory.flash
        if name == b"bind-v1":
            if self.bad == "bind":
                return bytes(256)
        elif name == b"plan-v1":
            if self.bad == "lost":
                raise OSError("no plan received")
            h = self.header(packet)
            h[104:168] = f.digest(self.pair[:4096])+f.digest(self.pair[4096:])
            return bytes(h)+self.pair
        elif name == b"pair-v1":
            assert packet[256:] == self.pair
        elif name in (b"create-v1",b"resume-v1"):
            for n, page in ((70,self.pair[:4096]),(102,self.pair[4096:]),(2,f.root(self.pair))):
                at = f.PROTECTED+n*4096
                if flash[at] == 255:
                    flash[at:at+4096] = page
                if self.bad == "one":
                    raise OSError("stopped at first page")
        elif name == b"select-v1":
            flash[0x10000:0x10020] = f.selection(f.digest(b"work"))
        elif name == b"accept-v1":
            flash[0x23000:0x23090] = f.acceptance(f.digest(b"work"))
        else:
            raise AssertionError(name)
        return bytes(self.header(packet))

    def stop(self):
        if self.bad == "holding":
            raise OSError("holding unknown")
        self.memory.in_service = False
        return self.memory.target


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "retained service tests")
class Exchange(unittest.TestCase):
    board,images,manifest,original = Staging.board,Staging.images,Staging.manifest,Staging.original
    def setUp(self):
        Staging.setUp(self)
        self.owner.allowed.extend(f.PREFIX[:-1])
        for row in f.PREFIX[:-1]:
            Staging.run_step(self)
        self.service = Service(self.memory)

    def step(self):
        return stage.service_step(self.store,self.memory,self.service,self.owner,self.kit,Staging.original)

    def test_handshake_resume_and_save_before_exit(self):
        self.service.bad = "hello"
        self.owner.allowed.append("enter-service")
        with self.assertRaises(log.Stop):
            self.step()
        self.assertFalse(self.service.commands)
        self.service.bad = "bind"
        self.owner.allowed.append("enter-service")
        with self.assertRaises(log.Stop):
            self.step()
        self.assertEqual(self.service.commands,[b"bind-v1"])
        self.assertEqual(stage.reconcile(self.store,self.memory,self.kit,Staging.original),"S0")
        self.service.bad = "holding"
        self.owner.allowed.extend(("enter-service","S0"))
        with self.assertRaises(OSError):
            self.step()
        self.assertEqual(self.store.pair,self.service.pair)
        self.assertEqual(self.store.checkpoint.phase,"S0")
        self.memory.in_service = False  # Independent confirmation of stopped service.
        self.assertEqual(stage.reconcile(self.store,self.memory,self.kit,Staging.original),"Q0")
        self.service.bad = "one"
        self.owner.allowed.extend(("enter-service","Q0","S1"))
        with self.assertRaises(OSError):
            self.step()
        self.assertEqual(stage.reconcile(self.store,self.memory,self.kit,Staging.original),"Q1")
        self.service.bad = None
        for seq,target in ((("Q1","S2.1"),"S3"),(("S3",),"S4"),(("S4",),"P1")):
            self.owner.allowed.extend(("enter-service",*seq))
            before = self.memory.reads
            self.assertEqual(self.step(),target)
            self.assertEqual(self.memory.reads-before,2)
        self.assertEqual(self.service.commands.count(b"plan-v1"),1)
        self.assertEqual(self.service.commands.count(b"resume-v1"),1)

    def test_lost_plan_never_reissued(self):
        self.service.bad = "lost"
        self.owner.allowed.extend(("enter-service","S0","enter-service","S0"))
        with self.assertRaises(OSError):
            self.step()
        with self.assertRaises(log.Stop):
            self.step()
        with self.assertRaises(log.Stop):
            stage.reconcile(self.store,self.memory,self.kit,Staging.original)
        self.assertEqual(self.service.commands.count(b"plan-v1"),1)

