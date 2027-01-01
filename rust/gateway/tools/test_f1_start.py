"""First-installation model, including durable cuts at each wire boundary."""
import os
from pathlib import Path
from struct import pack
import unittest
from unittest.mock import patch
from uuid import uuid4

import f1_install as f
import f1_start as start
from f1_journal import Stop


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "set F1_TEST_ROOT for retained test files")
class FirstStart(unittest.TestCase):
    board = b"BOARD1"
    images = (b"S1", b"work", b"service", b"N"*0x6000, b"test", b"working")
    manifest = f.inventory(9, board, images)
    pair = f.identity(board,b"I"*24,b"C"*24,b"M"*16)

    @classmethod
    def setUpClass(cls):
        cls.root = Path(os.environ["F1_TEST_ROOT"]) / uuid4().hex
        cls.root.mkdir(parents=True)
        (cls.root/"trusted").mkdir()
        cls.projection = start.empty_projection(cls.pair)
        cls.observation = dict(board=cls.board, held=True, exclusive=True, running=False)
        flash = bytearray(b"\xff"*f.SIZE)
        with cls.open_case("base", create=True) as s:
            for attempt in range(1,12):
                cls.observation["flash"] = bytes(flash)
                s.reserve(cls.observation, bytes([attempt])*32)
                command = s.issue(cls.observation)
                while command.startswith((b"bind-v1",b"pair-v1")):
                    state = {6:(0,0),7:(0,0),8:(3,0),9:(3,1)}[attempt]
                    s.confirm(cls.observation, command[:200]+bytes((0,5,*state))+bytes(52))
                    command = s.issue(cls.observation)
                reply = b""
                if attempt <= 5:
                    address = f.LAYOUT[attempt-1][0]
                    obj = cls.images[attempt-1]
                    flash[address:address+len(obj)] = obj
                elif attempt == 6:
                    reply = (command[:104] + f.digest(cls.pair[:4096]) + f.digest(cls.pair[4096:]) +
                             command[168:200]+bytes([0,5])+bytes(54)+cls.pair)
                elif attempt == 7:
                    for i, page in ((70,cls.pair[:4096]),(102,cls.pair[4096:]),(2,f.root(cls.pair))):
                        address = f.PROTECTED+i*4096
                        flash[address:address+4096] = page
                elif attempt == 8:
                    flash[0x10000:0x10020] = f.selection(f.digest(b"work"))
                elif attempt == 9:
                    flash[0x23000:0x23090] = f.acceptance(f.digest(b"work"))
                elif attempt == 10:
                    flash[0x540000:0xa40000] = b"\xff"*0x500000
                elif attempt == 11:
                    flash[:0x8000] = b"working".ljust(0x8000,b"\xff")
                cls.observation["flash"] = bytes(flash)
                s.settle(cls.observation, reply=reply)
        cls.read = start.Pass(cls.observation, cls.projection, f.digest(cls.projection))
        cls.other = start.Pass(cls.observation | {"flash":bytes(flash)}, memoryview(cls.projection).tobytes(),
                               f.digest(cls.projection))
        cls.grant = start.Grant(3, cls.board, b"I"*24, f.digest(b"work"), 0, 1)

    @classmethod
    def open_case(cls, name, **kw):
        return start.FirstBoot(cls.root/name, cls.root/"trusted"/name, cls.manifest, cls.images, **kw)

    def clone(self, name):
        for base in (self.root, self.root/"trusted"):
            (base/name).write_bytes((base/"base").read_bytes())
        return self.open_case(name)

    def launch(self, s):
        with patch.object(start.secrets,"token_bytes",side_effect=[b"z"*32,b"t"*32]):
            s.release(self.grant, self.read, self.other)

    def test_start(self):
        with self.clone("normal") as s:
            self.launch(s)
            self.assertEqual(s.outcome(), "WAIT")
            wire = s.exchange(b"GET-REL\0", 999999, opened=500000)
            (self.root/"release535.bin").write_bytes(wire)
            self.assertEqual(len(wire),535)
            self.assertEqual(f.digest(wire).hex(),
                             "cd3075b2dbcbd5ac23fb15fd1ce4ec8903ff479034929fd69cdb25c419f416e6")
            self.assertEqual(wire[128:136],b"start-v1")
            self.assertEqual(wire[384:416],f.digest(self.manifest))
            params = wire[416:]
            enter = b"ENTER\0\0\0"+wire[8:120]+bytes(8)
            ready = b"READY\0\0\0"+wire[8:128]
            self.assertEqual(s.exchange(enter,1000000),b"ACK-ENT\0"+enter[8:])
            self.assertEqual(s.outcome(),"WAIT")
            self.assertEqual(s.exchange(b"BASE-W"+params,5000000),b"BASE-A"+params)
            root = start.registered_root(self.pair)
            for step, old in ((1,1),(3,2)):
                event = b"BASE-C"+params[:70]+pack("<QQBQ",old,2,step,0)+f.digest(root)
                self.assertIsNone(s.exchange(event,6000000))
            self.assertEqual(s.exchange(ready,40_000_000),b"ACK-RDY\0"+ready[8:])
        with self.open_case("normal") as s:
            self.assertEqual(s.outcome(),"W3")
            with self.assertRaises(Stop):
                self.launch(s)
            with self.assertRaises(Stop):
                s.exchange(ready,40_000_000)

    def test_bad_inspection(self):
        from dataclasses import replace
        with self.clone("bad") as s:
            for bad in (self.read, replace(self.other, digest=bytes(32)),
                        replace(self.other, projection=self.projection[:-1]),
                        replace(self.other, observation=self.other.observation | {"held":False})):
                with self.assertRaises(Stop):
                    s.release(self.grant,self.read,bad)
            with self.assertRaises(Stop):
                s.release(replace(self.grant,mode=1),self.read,self.other)
            self.assertIsNone(s.checkpoint.release)

    def test_release_restart_and_late_request(self):
        with self.clone("late") as s:
            self.launch(s)
            with self.assertRaises(Stop):
                s.exchange(b"GET-REL\0", 500000, opened=0)
            with self.assertRaises(Stop):
                s.exchange(b"GET-REL\0", 1, opened=0)
        with self.open_case("late") as s:
            self.assertEqual(s.outcome(),"W1")
            with self.assertRaises(Stop):
                s.exchange(b"GET-REL\0",1,opened=0)

    def test_echo_stops_after_enter(self):
        with self.clone("echo") as s:
            self.launch(s)
            wire = s.exchange(b"GET-REL\0",200,opened=100)
            enter = b"ENTER\0\0\0"+wire[8:120]+bytes(8)
            ack = s.exchange(enter,500100)
            self.assertNotEqual(enter,ack)
            with self.assertRaises(Stop):
                s.exchange(enter,500200)
        with self.open_case("echo") as s:
            self.assertEqual(s.outcome(),"W2")

class ReadyLimit(unittest.TestCase):
    def state(self):
        s = object.__new__(start.FirstBoot)
        s._stage, s._last, s._opened = "ready", 5_500_000, 500_000
        s._reply = None
        release = b"RELEASE\0" + bytes(120)
        s.checkpoint = f.Journal(9,b"BOARD1",bytes(32),"P3",bytes(32),
                                 issued=True,release=release,registered=True)
        return s

    def test_limit_includes_bootloader_and_ack(self):
        ready = b"READY\0\0\0" + bytes(120)
        s = self.state()
        s._apply(b"W",pack("<QQ",40_000_000,s._opened)+ready)
        self.assertEqual(s._reply,b"ACK-RDY\0"+ready[8:])
        self.assertEqual(s.checkpoint.ready,ready)
        s = self.state()
        with self.assertRaises(Stop):
            s._apply(b"W",pack("<QQ",40_000_001,s._opened)+ready)
        self.assertIsNone(s._reply)
        self.assertIsNone(s.checkpoint.ready)
        self.assertEqual(s._stage,"ready")
