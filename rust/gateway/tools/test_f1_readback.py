"""Only synthetic ports, no OS discovery, USB, serial or board interaction."""
from contextlib import contextmanager
from dataclasses import replace
import os
from pathlib import Path
from struct import pack
import unittest
from unittest.mock import patch
from uuid import uuid4

import f1_readback as r
from f1_journal import Stop


class FakeRom:
    IS_STUB = False
    sync_stub_detected = False
    def __init__(self):
        self.board = b"BOARD1"
        self.reads = []
        self.ids = 0
        self.security = {"chip_id":9,"flags":0,"flash_crypt_cnt":0}
        self.changed = False

    def sync(self):
        pass

    def get_security_info(self, cache):
        assert cache is False
        return self.security

    def read_mac(self):
        return tuple(self.board)

    def flash_id(self, cache):
        assert cache is False
        self.ids += 1
        return 0x1940ef

    def read_flash_slow(self, offset, length, progress_fn):
        self.reads.append(offset)
        if offset == 0 and len(self.reads)>1 and self.changed:
            return bytes(length)
        return b"\xff"*length


class Authority:
    def __init__(self):
        self.record = None

    def consume(self, plan, nonce):
        if self.record:
            return None
        self.record = r.Permit(plan,nonce,1)
        return self.record

    def reread(self, sequence):
        return self.record


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "set F1_TEST_ROOT for retained test files")
class ReadTests(unittest.TestCase):
    def setUp(self):
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        root.mkdir(parents=True)
        self.plan = r.Plan(r.Target(b"BOARD1", b"COM91", pack("<IB",0,0), r.f.SIZE,b"C"*32),
                           r.Usb(r"USB\VID_1234&PID_5678\ABC123", r"\Device\Demo91"),
                           0x1940ef, root/"backup.bin", b"A"*32,b"E"*32,b"J"*32)
        self.owner = Authority()
        self.rom = FakeRom()
        self.probe = self.enterContext(patch.object(r,"_usb_matches",return_value=True))
        @contextmanager
        def open_rom(port,usb):
            self.assertEqual(usb,self.plan.usb)
            self.assertEqual(port, "COM91")
            yield self.rom, {0x19:"32MB"}
        self.open = self.enterContext(patch.object(r,"_rom",side_effect=open_rom))

    def test_no_port_fallback(self):
        for port in (b"",b"COM5",b"com5",b"COM05",b"COM91 ",b"socket://test"):
            with self.assertRaises(Stop):
                r.capture(replace(self.plan,target=replace(self.plan.target,port=port)),self.owner)
        self.probe.assert_not_called()
        self.open.assert_not_called()

    def test_wrong_usb_or_permission_before_open(self):
        self.probe.return_value = False
        with self.assertRaises(Stop):
            r.capture(self.plan,self.owner)
        self.probe.return_value = True
        with self.assertRaises(Stop):
            r.capture(replace(self.plan,jedec_approval=b""),Authority())
        fake = Authority()
        fake.reread = lambda seq: replace(fake.record,nonce=b"x"*32)
        with self.assertRaises(Stop):
            r.capture(self.plan,fake)
        self.open.assert_not_called()

    def test_change_between_checks(self):
        self.probe.side_effect = [True,False]
        with self.assertRaises(Stop):
            r.capture(self.plan,self.owner)
        self.assertEqual(self.rom.ids,0)
        self.assertFalse(self.rom.reads)

    def test_foreign_board_protection_and_stub(self):
        self.rom.board = b"BOARD2"
        with self.assertRaises(Stop):
            r.capture(self.plan,Authority())
        self.rom.board = b"BOARD1"
        self.rom.security["flags"] = 4
        with self.assertRaises(Stop):
            r.capture(self.plan,Authority())
        self.rom.security["flags"] = 0
        self.rom.sync_stub_detected = True
        with self.assertRaises(Stop):
            r.capture(self.plan,Authority())
        self.assertEqual(self.rom.ids,0)
        self.assertFalse(self.rom.reads)

    def test_wrong_flash_or_changed_read(self):
        with self.assertRaises(Stop):
            r.capture(replace(self.plan,jedec=0x1940aa),Authority())
        self.assertFalse(self.rom.reads)
        self.rom.changed = True
        with self.assertRaises(Stop):
            r.capture(self.plan,Authority())
        self.assertFalse(self.plan.destination.exists())

    def test_backup_reread_no_overwrite(self):
        result = r.capture(self.plan,self.owner)
        self.assertEqual(result,r.f.BLANK_HASH)
        self.assertEqual(r.f.digest(self.plan.destination.read_bytes()),result)
        self.assertEqual(self.rom.reads.count(0),2)
        with self.assertRaises(Stop):
            r.capture(self.plan,Authority())
        self.open.assert_called_once()

    def test_initial_identity_without_board_guess(self):
        plan = r.Identify(self.plan.target.port,self.plan.usb,b"A"*32,b"E"*32,b"C"*32)
        class Owner:
            def __init__(self):
                self.approved = []
            def consume(self, request, nonce):
                receipt = r.Permit(request,nonce,len(self.approved)+1)
                self.approved.append(receipt)
                return receipt
            def reread(self, sequence):
                return self.approved[sequence-1]
        owner = Owner()
        identity = r.identify(plan, owner)
        self.assertEqual(identity.board,b"BOARD1")
        self.assertEqual(identity.flags,0)
        self.assertEqual(identity.crypt_count,0)
        self.assertEqual(identity.jedec,0x1940ef)
        self.assertEqual(len(owner.approved),2)
        self.assertEqual(owner.approved[1].plan.board,identity.board)
        self.assertEqual(self.rom.ids,1)
        self.assertFalse(self.rom.reads)

    def test_initial_no_probe_without_second_right(self):
        plan = r.Identify(self.plan.target.port,self.plan.usb,b"A"*32,b"E"*32,b"C"*32)
        with self.assertRaises(Stop):
            r.identify(plan,self.owner)
        self.assertEqual(self.rom.ids,0)
        with self.assertRaises(Stop):
            r.identify(replace(plan,port=b"COM5"),Authority())
        self.open.assert_called_once()
