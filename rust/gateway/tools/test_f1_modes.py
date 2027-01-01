"""Synthetic serial and ROM only. No OS port access."""
from dataclasses import replace
from struct import pack
import unittest
from unittest.mock import Mock, patch

import f1_modes as m
from f1_journal import Stop
from f1_wire import ServiceLink


class Serial:
    def __init__(self):
        self.is_open = False
        self.events = []
        self.data = b""
        self.baudrate, self.bytesize, self.parity, self.stopbits = 115200,8,"N",1
        self.xonxoff = self.rtscts = self.dsrdtr = False
        self.exclusive = True

    def open(self):
        self.events.append("open")
        self.is_open = True

    def close(self):
        self.events.append("close")
        self.is_open = False

    def setRTS(self, value):
        self.events.append(("RTS",value))

    def setDTR(self, value):
        self.events.append(("DTR",value))
        self.dtr = value

    def reset_input_buffer(self):
        self.events.append("purge")

    def reset_output_buffer(self):
        self.events.append("txpurge")

    def read(self, n):
        data,self.data = self.data[:n],self.data[n:]
        return data

    @property
    def in_waiting(self):
        return len(self.data)


class ModesTest(unittest.TestCase):
    def setUp(self):
        self.target = m.Target(b"BOARD1",b"COM91",bytes(5),m.f.SIZE,b"C"*32)
        self.kit = m.Kit(self.target,7,b"M"*32,m.f.BLANK_HASH,b"A"*32,b"R"*32,b"S"*32)
        usb = m.r.Usb(r"USB\VID_10C4&PID_EA60\SYNTH",r"\Device\Fake")
        self.plan = m.Plan(self.kit,usb,b"E"*32,b"J"*32)
        self.packet = pack("<8sQQ32s6s2x32s24sQ",b"RELEASE",7,1,b"C"*32,b"BOARD1",
                           b"W"*32,b"I"*24,1)
        self.owner = Mock()
        self.owner.consume.side_effect = self.grant
        self.owner.custody.return_value = True
        self.s = Serial()
        self.rom = Mock(IS_STUB=False,sync_stub_detected=False)
        self.rom.flush_input.side_effect = self.s.reset_input_buffer
        self.rom.get_security_info.return_value = dict(chip_id=9,flags=0,flash_crypt_cnt=0)
        self.rom.read_mac.return_value = b"BOARD1"
        self.enterContext(patch.object(m,"_serial",return_value=self.s))
        self.enterContext(patch.object(m,"_rom",return_value=self.rom))
        self.enterContext(patch.object(m,"sleep",side_effect=self.s.events.append))
        self.check = self.enterContext(patch.object(m.r,"_usb_matches",return_value=True))

    def grant(self, plan, nonce):
        result = m.r.Permit(plan,nonce,1)
        self.owner.reread.return_value = result
        return result

    def test_service_and_rom(self):
        link = ServiceLink(m.Modes(replace(self.plan,preamble=b"ROM\r\n"),self.owner))
        self.s.data = b"ROM\r\n"+bytes(256)
        self.assertEqual(link.start(self.kit),bytes(256))
        self.assertTrue(self.s.is_open)
        self.assertEqual(link.stop(),self.target)
        self.assertFalse(self.s.is_open)
        self.rom.sync.assert_called_once()
        self.rom.flash_spi_attach.assert_called_once_with(0)
        self.assertEqual(self.s.events,["open",("RTS",True),("DTR",False),0.1,"purge",
            ("RTS",False),("DTR",False),"purge",("DTR",False),("RTS",True),("DTR",False),
            0.1,("DTR",True),("RTS",False),("DTR",True),0.05,("DTR",False),0.2,0.05,"purge","txpurge","close"])

    def test_release_once(self):
        with m.Modes(replace(self.plan,release=self.packet),self.owner) as modes:
            stream,origin = modes.boot(self.packet)
            self.assertIs(stream,self.s)
            self.assertGreater(origin,0)
            with self.assertRaises(Stop):
                modes.boot(self.packet)
            with self.assertRaises(Stop):
                modes.hold()
        self.assertEqual(self.s.events.count(("RTS",False)),1)
        self.assertFalse(self.s.is_open)

    def test_refuse_before_open(self):
        for plan in (replace(self.plan,wiring=bytes(32)),replace(self.plan,
                     kit=replace(self.kit,target=replace(self.target,port=b"COM5"))),
                     replace(self.plan,release=self.packet[:-1])):
            with self.assertRaises(Stop):
                m.Modes(plan,self.owner).enter_service(plan.kit)
        with self.assertRaises(Stop):
            m.Modes(replace(self.plan,release=self.packet),self.owner).boot(bytes(128))
        self.owner.custody.return_value = False
        with self.assertRaises(Stop):
            m.Modes(self.plan,self.owner).enter_service(self.kit)
        self.owner.custody.return_value = True
        self.check.return_value = False
        with self.assertRaises(Stop):
            m.Modes(self.plan,self.owner).enter_service(self.kit)
        self.assertEqual(self.s.events,[])

    def test_swap_on_open(self):
        self.check.side_effect = [True,False]
        modes = m.Modes(self.plan,self.owner)
        with self.assertRaises(Stop):
            modes.enter_service(self.kit)
        with self.assertRaises(Stop):
            modes.hold()
        self.assertEqual(self.s.events,["open","close"])

    def test_busy_no_retry(self):
        self.s.open = Mock(side_effect=PermissionError)
        modes = m.Modes(self.plan,self.owner)
        with self.assertRaises(PermissionError):
            modes.enter_service(self.kit)
        with self.assertRaises(Stop):
            modes.enter_service(self.kit)
        self.s.open.assert_called_once()

    def test_sync_timeout_one_reset(self):
        modes = m.Modes(self.plan,self.owner)
        modes.enter_service(self.kit)
        self.s.events.clear()
        self.rom.sync.side_effect = TimeoutError()
        with self.assertRaises(TimeoutError):
            modes.hold()
        self.rom.sync.assert_called_once()
        self.rom.connect.assert_not_called()
        self.assertEqual(self.s.events.count(("RTS",True)),1)
        self.assertFalse(self.s.is_open)
        with self.assertRaises(Stop):
            modes.hold()

    def test_late_boot_message(self):
        modes = m.Modes(self.plan,self.owner)
        modes.enter_service(self.kit)
        self.s.events.clear()
        def incoming(delay):
            self.s.events.append(delay)
            if delay==0.2:
                self.s.data = b"boot:0x0 waiting for download"
        with patch.object(m,"sleep",incoming):
            self.assertEqual(modes.hold(),self.target)
        self.assertEqual(self.s.events.count(("RTS",True)),1)
        self.rom.cache.update.assert_called_once_with(usb_vid=0x10c4,usb_pid=0xea60)
        self.rom.sync.assert_called_once()
        self.assertIn(0.2,self.s.events)
        self.assertFalse(self.s.data)

    def test_unstable_uart(self):
        modes = m.Modes(self.plan,self.owner)
        modes.enter_service(self.kit)
        with patch.object(m,"sleep",lambda _:setattr(self.s,"data",b"noise")),self.assertRaises(Stop):
            modes.hold()
        self.rom.sync.assert_not_called()
        self.assertFalse(self.s.is_open)

    def test_wrong_rom(self):
        modes = m.Modes(self.plan,self.owner)
        modes.enter_service(self.kit)
        self.rom.read_mac.return_value = b"OTHER1"
        with self.assertRaises(Stop):
            modes.hold()
        self.assertFalse(self.s.is_open)

        self.rom.flash_spi_attach.assert_not_called()

    def test_unknown_preamble(self):
        self.s.data = b"bad"
        modes = m.Modes(replace(self.plan,preamble=b"ROM"),self.owner)
        with self.assertRaises(Stop):
            modes.enter_service(self.kit)
        self.assertFalse(self.s.is_open)
        self.assertEqual(self.s.events.count(("RTS",False)),1)

    def test_line_rejection_is_terminal(self):
        win = Mock()
        win.EscapeCommFunction.return_value = 0
        checked = m._checked_serial(Serial,win)()
        checked._port_handle = object()
        checked._rts_state = True
        checked._dtr_state = False
        with self.assertRaises(Stop):
            checked._update_dtr_state()
        self.s.setRTS = Mock(side_effect=lambda _: checked._update_rts_state())
        modes = m.Modes(self.plan,self.owner)
        with self.assertRaises(Stop):
            modes.enter_service(self.kit)
        with self.assertRaises(Stop):
            modes.enter_service(self.kit)
        self.assertEqual(win.EscapeCommFunction.call_count,2)
        self.assertFalse(self.s.is_open)
