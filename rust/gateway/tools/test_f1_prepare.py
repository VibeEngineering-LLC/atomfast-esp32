"""CP210x emulator only. No system ports, enumeration or real credentials."""
from dataclasses import replace
import os
from pathlib import Path
from secrets import token_bytes
import unittest
from unittest.mock import Mock, patch
from uuid import uuid4

import f1_authority as a
import f1_modes as m
import f1_prepare as p
import f1_readback as r
from f1_journal import Stop
from test_f1_modes import Serial


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"),"set F1_TEST_ROOT for retained examples")
class PrepareTest(unittest.TestCase):
    def setUp(self):
        root = Path(os.environ["F1_TEST_ROOT"]) / uuid4().hex
        self.data, self.anchor = root/"local"/"data", root/"protected"/"anchor"
        self.data.parent.mkdir(parents=True)
        self.anchor.parent.mkdir()
        self.usb = r.Usb(r"USB\VID_10C4&PID_EA60\SYNTH",r"\Device\Fake")
        self.ident = r.Identify(b"COM91",self.usb,b"A"*32,b"P"*32,b"C"*32)
        self.plan = p.Prepare(self.ident,b"W"*32)
        self.line = Serial()
        self.chip = Mock(IS_STUB=False,sync_stub_detected=False)
        self.chip.flush_input.side_effect = self.line.reset_input_buffer
        self.chip.get_security_info.return_value = dict(chip_id=9,flags=0,flash_crypt_cnt=0)
        self.factory = self.enterContext(patch.object(m,"_serial",return_value=self.line))
        self.enterContext(patch.object(m,"_rom",return_value=self.chip))
        self.enterContext(patch.object(m,"sleep",side_effect=self.line.events.append))
        self.usb_matches = self.enterContext(patch.object(r,"_usb_matches",return_value=True))
        self.grant = Mock(side_effect=self.allow)
        self.held = True

    def allow(self,req,n,head,nonce):
        key,task = a.fingerprint(req), token_bytes(32)
        return (a.Order(task,self.ident.custody,n,head,key),
                a.Approval(task,n,head,key,nonce,token_bytes(32)))

    def authority(self,create=False):
        return a.Authority(self.data,self.anchor,self.ident.custody,
                           lambda target: target==self.ident and self.held,self.grant,create=create)

    def test_only_once_and_separate_identify(self):
        with self.authority(True) as owner:
            self.factory.side_effect = lambda: self.checked_open(owner)
            self.assertEqual(p.prepare(self.plan,owner),owner.reread(1))
            self.chip.sync.assert_called_once_with()
            self.chip.get_security_info.assert_called_once_with(cache=False)
            self.chip.flash_spi_attach.assert_called_once_with(0)
            self.chip.read_mac.assert_not_called()
            self.chip.flash_id.assert_not_called()
            self.assertEqual(self.line.events,["open","purge",("DTR",False),("RTS",True),("DTR",False),
                0.1,("DTR",True),("RTS",False),("DTR",True),0.05,("DTR",False),0.2,0.05,"purge","txpurge","close"])
            self.assertEqual(self.grant.call_count,1)
            r._consume(owner,self.ident)
            self.assertEqual(owner.reread(2).plan,self.ident)
        with self.authority() as owner,self.assertRaises(Stop):
            p.prepare(replace(self.plan,wiring=b"Z"*32),owner)
        self.factory.assert_called_once()
        self.assertEqual(self.grant.call_count,2)

    def checked_open(self,owner):
        self.assertEqual(owner.reread(1).plan,self.plan)
        self.assertGreater(self.anchor.stat().st_size,32)
        self.assertEqual(self.line.events,[])
        return self.line

    def test_unapproved_target_or_wiring(self):
        with self.authority(True) as owner:
            for session in (replace(self.ident,port=b"COM5"),
                            replace(self.ident,usb=replace(self.usb,instance=r"USB\VID_1234&PID_EA60\BAD")),
                            replace(self.ident,preparation=bytes(32))):
                with self.assertRaises(Stop):
                    p.prepare(p.Prepare(session,self.plan.wiring),owner)
            with self.assertRaises(Stop):
                p.prepare(replace(self.plan,wiring=bytes(32)),owner)
        self.factory.assert_not_called()
        self.grant.assert_not_called()

    def test_no_automatic_approval(self):
        self.grant.side_effect = lambda *args: None
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.factory.assert_not_called()

    def test_no_late_reset(self):
        with self.authority(True) as owner:
            r._consume(owner,self.ident)
            with self.assertRaises(Stop):
                p.prepare(self.plan,owner)
        self.grant.assert_called_once()
        self.factory.assert_not_called()

    def test_swap_after_open(self):
        self.usb_matches.side_effect = lambda *args: not self.line.is_open
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.assertEqual(self.line.events,["open","close"])

    def test_uncertain_control_line_never_retried(self):
        self.line.setRTS = Mock(side_effect=OSError("interrupted"))
        with self.authority(True) as owner,self.assertRaises(OSError):
            p.prepare(self.plan,owner)
        with self.authority() as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.line.setRTS.assert_called_once()
        self.assertFalse(self.line.is_open)
        self.chip.sync.assert_not_called()

    def test_no_sync_retry(self):
        self.chip.sync.side_effect = TimeoutError()
        with self.authority(True) as owner,self.assertRaises(TimeoutError):
            p.prepare(self.plan,owner)
        self.chip.sync.assert_called_once()
        self.chip.connect.assert_not_called()
        self.chip.get_security_info.assert_not_called()
        self.assertEqual(self.line.events.count(("RTS",True)),1)
        self.assertFalse(self.line.is_open)
        with self.authority() as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.factory.assert_called_once()

    def test_detect_stub(self):
        self.chip.sync_stub_detected = True
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.chip.get_security_info.assert_not_called()
        self.assertFalse(self.line.is_open)

    def test_wrong_chip(self):
        self.chip.get_security_info.return_value["chip_id"] = 0
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.assertFalse(self.line.is_open)

        self.chip.flash_spi_attach.assert_not_called()

    def test_no_attach_on_protected_rom(self):
        self.chip.get_security_info.return_value["flags"] = 4
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.chip.flash_spi_attach.assert_not_called()

    def test_no_attach_after_custody_loss(self):
        def info(cache):
            self.held = False
            return dict(chip_id=9,flags=0,flash_crypt_cnt=0)
        self.chip.get_security_info.side_effect = info
        with self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.chip.flash_spi_attach.assert_not_called()

    def test_attach_failure_spends_attempt(self):
        self.chip.flash_spi_attach.side_effect = OSError("lost ACK")
        with self.authority(True) as owner,self.assertRaises(OSError):
            p.prepare(self.plan,owner)
        self.chip.flash_spi_attach.assert_called_once_with(0)
        self.assertFalse(self.line.is_open)
        with self.authority() as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.factory.assert_called_once()

    def test_disconnected_while_held(self):
        def lose(delay):
            self.held = False
        with patch.object(m,"sleep",lose),self.authority(True) as owner,self.assertRaises(Stop):
            p.prepare(self.plan,owner)
        self.assertEqual(self.line.events,["open","purge",("DTR",False),("RTS",True),("DTR",False),"close"])
        self.chip.sync.assert_not_called()

    def test_anchor_failure(self):
        def interrupted(stream,blob):
            raise OSError("anchor not persisted")
        with self.authority(True) as owner,patch.object(a,"_append",interrupted),self.assertRaises(OSError):
            p.prepare(self.plan,owner)
        self.factory.assert_not_called()
