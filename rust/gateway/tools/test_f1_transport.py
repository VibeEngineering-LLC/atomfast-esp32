"""F02 transport tests use a synthetic port and an in-memory ESP32-S3 only."""
import unittest
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from struct import pack, unpack_from
from types import SimpleNamespace
from unittest.mock import patch

import f1_install as f
import f1_journal as j
import f1_readback as r
import f1_stage as st
import f1_transport as tr


class Fake:
    IS_STUB = True
    CHIP_NAME = "ESP32-S3"
    FLASH_SECTOR_SIZE = f.PAGE
    FLASH_WRITE_SIZE = 16384
    ESP_CMDS = {"FLASH_DATA": 3}
    secure_download_mode = False
    stub_is_disabled = False
    sync_stub_detected = False

    def __init__(self, data):
        self.data = bytearray(data)
        self.writes = []
        self.addresses = []
        self._port = SimpleNamespace(is_open=True, baudrate=115200, port="COM91", exclusive=True)
        self.cache = {}
        self.fault = None
        self.jedec = 0x1940ef

    def get_security_info(self, cache):
        return dict(chip_id=9, flags=0, flash_crypt_cnt=0)

    def read_mac(self):
        return b"BOARD1"

    def flash_id(self, cache):
        return self.jedec

    def get_secure_boot_enabled(self):
        return 0

    def get_flash_encryption_enabled(self):
        return False

    def flash_set_parameters(self, size):
        self.size = size

    def flash_type(self):
        return 1

    def sync(self):
        pass

    def run_stub(self, stub):
        self.IS_STUB = True
        return self

    def read_flash(self, address, size):
        self.addresses.append(address)
        if self.fault == "wrap":
            address %= f.SIZE//2
        if self.fault == "short":
            size -= 1
        return bytes(self.data[address:address+size])

    def erase_region(self, address, size):
        self.writes.append(("erase", address, size))
        self.data[address:address+size] = b"\xff"*size

    def flash_begin(self, size, address, **kwargs):
        self.writes.append(("begin", address, size))
        self.offset = address
        self.data[address:address+size] = b"\xff"*size
        return size//self.FLASH_WRITE_SIZE

    def checksum(self, data):
        return 0

    def check_command(self, desc, op, data, chk):
        length, seq, zero, zero2 = unpack_from("<IIII",data)
        assert op == 3 and length == len(data)-16 and zero == zero2 == 0
        start = self.offset + seq*self.FLASH_WRITE_SIZE
        self.writes.append(("data", start, length))
        self.data[start:start+length] = data[16:]
        if self.fault == "lost":
            raise OSError("lost ACK")

    def flash_finish(self, reboot):
        assert reboot is False
        if self.fault == "neighbour":
            self.data[-1] = 0
        self.writes.append(("finish",))


class Tests(unittest.TestCase):
    images = (b"T"*3072,b"W"*65536,b"S"*65536,b"N"*0x6000,b"L"*20481,b"R"*20123)
    target = st.Target(b"BOARD1",b"COM91",bytes(5),f.SIZE,b"C"*32)
    kit = st.Kit(target,1,f.digest(f.inventory(1,target.board,images)),f.BLANK_HASH,
                 b"A"*32,b"B"*32,b"D"*32)
    plan = r.Plan(target,r.Usb(r"USB\VID_1234&PID_5678\FAKE",r"\Device\Fake"),
                  0x1940ef,Path.cwd()/"synthetic-only",b"A"*32,b"P"*32,b"J"*32)

    def setUp(self):
        self.hw = Fake(b"\xff"*f.SIZE)
        self.hw.IS_STUB = False
        self.held = True
        self.enterContext(patch.object(r,"_usb_matches",return_value=True))
        self.enterContext(patch.object(tr,"_pinned",return_value=object()))
        @contextmanager
        def rom(port, usb):
            yield self.hw, {0x19:"32MB"}
        self.open = self.enterContext(patch.object(r,"_rom",side_effect=rom))

    def consume(self, plan, nonce):
        self.permit = r.Permit(plan,nonce,1)
        return self.permit

    def reread(self, seq):
        return self.permit

    def session(self, **kwargs):
        return tr.session(self.plan,self,lambda target:self.held,**kwargs)

    def test_buffer_failure_stops_before_speed(self):
        from serial import win32
        self.hw._port._port_handle = 67
        with patch.object(win32,"SetupComm",return_value=0) as setup, \
                patch.object(self.hw,"change_baud",create=True) as switch:
            with self.assertRaises(j.Stop),self.session(stub_baud=921600):
                self.fail()
            setup.assert_called_once_with(67,1<<20,4096)
            switch.assert_not_called()
        self.assertFalse(self.hw.addresses)

    def test_stub_baud(self):
        from serial import win32
        self.hw._port._port_handle = 55
        setup = self.enterContext(patch.object(win32,"SetupComm",return_value=1))
        from f1_authority import fingerprint
        def change(baud):
            self.assertTrue(self.hw.IS_STUB)
            self.assertEqual(self.hw._port.baudrate,115200)
            setup.assert_called_once_with(55,1<<20,4096)
            self.assertEqual(self.permit.plan.stub_baud,baud)
            self.hw._port.baudrate = baud
        with patch.object(self.hw,"change_baud",side_effect=change,create=True) as switch:
            with self.session(stub_baud=921600) as memory:
                self.assertEqual(self.hw._port.baudrate,921600)
                self.assertNotEqual(fingerprint(self.permit.plan),fingerprint(tr.Access(self.plan,None)))
                self.hw._port.baudrate = 115200
                with self.assertRaises(j.Stop):
                    memory.read()
            switch.assert_called_once_with(921600)
        self.assertFalse(self.hw.addresses)

    def test_no_fallback(self):
        from serial import win32
        self.hw._port._port_handle = 66
        self.enterContext(patch.object(win32,"SetupComm",return_value=1))
        for baud in (True,921600.0,460800,None):
            with self.assertRaises(j.Stop),self.session(stub_baud=baud):
                self.fail()
        self.assertFalse(self.open.called)
        with patch.object(self.hw,"change_baud",create=True) as switch:
            with self.assertRaises(j.Stop),self.session(stub_baud=921600):
                self.fail()
            switch.assert_called_once_with(921600)
        self.assertFalse(self.hw.addresses)

    def test_incorrect_permit(self):
        def wrong(plan,nonce):
            return r.Permit(replace(plan,stub_baud=115200),nonce,1)
        with patch.object(self,"consume",side_effect=wrong):
            with self.assertRaises(j.Stop),self.session(stub_baud=921600):
                self.fail()
        self.assertFalse(self.open.called)

    def test_upper_address_and_exclusivity(self):
        self.hw.data[-1] = 7
        with self.session() as memory:
            self.assertEqual(memory.read().flash[-1],7)
            self.assertEqual(self.hw.size,f.SIZE)
            self.assertIn(1<<24,self.hw.addresses)
            with self.assertRaises(j.Stop),self.session():
                self.fail()
        with self.assertRaises(j.Stop):
            memory.read()
        self.assertEqual(self.open.call_count,1)

    def test_guarded_open(self):
        for port in (b"COM5",b"com91",b"COM0"):
            with self.assertRaises(j.Stop),tr.session(replace(self.plan,target=replace(self.target,port=port)),self,lambda t:True):
                self.fail()
        self.assertFalse(self.open.called)

    def test_wrong_jedec(self):
        self.hw.jedec = 0x1840ef
        with self.assertRaises(j.Stop),self.session():
            self.fail()
        self.assertFalse(self.hw.addresses)

    def test_reject_alias(self):
        self.hw.data[0] = 1
        self.hw.fault = "wrap"
        with self.session() as memory, self.assertRaises(j.Stop):
            memory.read()

    def test_short_and_lost_custody(self):
        with self.session() as memory:
            self.hw.fault = "short"
            with self.assertRaises(j.Stop):
                memory.read()
            self.hw.fault = None
            with self.assertRaises(j.Stop):
                memory.read()
        self.hw.IS_STUB = False
        with self.session() as memory, self.assertRaises(j.Stop):
            self.held = False
            memory.read()

    def prepare(self, phase):
        addr, size = f.LAYOUT[2 if phase=="P1" else 5 if phase=="P2" else f.PREFIX.index(phase)]
        pair = None
        if phase in ("P1","P2"):
            pair = f.identity(self.target.board,b"I"*24,b"X"*24,b"M"*16)
            for offset, data in ((f.PROTECTED+70*f.PAGE,pair[:4096]),(f.PROTECTED+102*f.PAGE,pair[4096:]),
                                 (f.PROTECTED+2*f.PAGE,f.root(pair)),(0x10000,f.selection(f.digest(self.images[1]))),
                                 (0x23000,f.acceptance(f.digest(self.images[1])))):
                self.hw.data[offset:offset+len(data)] = data
        for i in range(5 if pair else f.PREFIX.index(phase)):
            if phase=="P2" and i==2:
                continue
            offset = f.LAYOUT[i][0]
            self.hw.data[offset:offset+len(self.images[i])] = self.images[i]
        checkpoint = f.Journal(1,self.target.board,self.kit.manifest,phase,f.digest(pair) if pair else None,
                               issued=True,attempt=1,challenge=b"Q"*32)
        media = j._media(self.hw.data)
        frame = j._frame(checkpoint,j._command(phase),media,pair,phase)
        prior = b"H"*32
        head = f.digest(prior+b"I"+pack("<I",len(frame))+frame)
        self.store = SimpleNamespace(images=self.images,checkpoint=checkpoint,pair=pair,_head=head,
                                     _pending=j._command(phase),_live=True,_load=lambda:None)
        _, data, dest = st._change(self.store)
        request = st.Request(self.kit,1,b"Q"*32,prior,phase,dest,addr,len(data),
                             f.digest(self.hw.data[addr:addr+len(data)]),f.digest(data),f.digest(self.hw.data),frame)
        return request,data

    def writable(self):
        return self.session(store=self.store,kit=self.kit)

    def test_all_stage_ranges(self):
        for phase in (*f.PREFIX[:-1],"P1","P2"):
            with self.subTest(phase=phase):
                self.hw.IS_STUB = False
                self.hw.data[:] = b"\xff"*f.SIZE
                self.hw.writes.clear()
                req,data = self.prepare(phase)
                expected = self.hw.data.copy()
                expected[req.address:req.address+len(data)] = data
                with self.writable() as memory:
                    memory.compare_replace(req,data)
                    self.assertEqual(self.hw.data,expected)
                    self.assertEqual(self.hw.writes[0][1:],(req.address,(len(data)+4095)//4096*4096))
                    with self.assertRaises(j.Stop):
                        memory.compare_replace(req,data)

    def test_wrong_command_address_digest_or_phase(self):
        req,data = self.prepare("P0.0")
        for bad in (replace(req,address=0),replace(req,phase="P1"),replace(req,snapshot=bytes(32)),
                    replace(req,command=b""),replace(req,length=0x2000000),replace(req,journal_head=b"K"*32)):
            self.hw.IS_STUB=False
            with self.writable() as memory, self.assertRaises(j.Stop):
                memory.compare_replace(bad,data)
        self.assertFalse(self.hw.writes)

    def test_no_write_in_backup_mode(self):
        req,data = self.prepare("P0.0")
        with self.session() as memory, self.assertRaises(j.Stop):
            memory.compare_replace(req,data)
        self.assertFalse(self.hw.writes)

    def test_lost_ack_never_retried(self):
        req,data = self.prepare("P0.0")
        self.hw.fault = "lost"
        with self.writable() as memory:
            with self.assertRaises(OSError):
                memory.compare_replace(req,data)
            with self.assertRaises(j.Stop):
                memory.compare_replace(req,data)
        self.assertEqual([w[0] for w in self.hw.writes],["begin","data"])

    def test_adjacent_corruption(self):
        req,data = self.prepare("P0.0")
        self.hw.fault = "neighbour"
        with self.writable() as memory, self.assertRaises(j.Stop):
            memory.compare_replace(req,data)

    def test_refuse_native_usb_and_denied_access(self):
        usb = replace(self.plan.usb,instance=r"USB\VID_303A&PID_1001\FAKE")
        with self.assertRaises(j.Stop),tr.session(replace(self.plan,usb=usb),self,lambda t:True):
            self.fail()
        with patch.object(self,"consume",return_value=None),self.assertRaises(j.Stop),self.session():
            self.fail()
        self.assertFalse(self.open.called)

    def test_reject_rom_fallback_protection_and_wrong_flash_type(self):
        for method, result in (("get_secure_boot_enabled",1),("get_flash_encryption_enabled",True),
                               ("flash_type",0),("run_stub",self.hw)):
            with self.subTest(method=method),patch.object(self.hw,method,return_value=result):
                with self.assertRaises(j.Stop),self.session():
                    self.fail()
        self.assertFalse(self.hw.addresses)

    def test_capture_requires_equal_complete_reads(self):
        def changed(address,length):
            if address == 0:
                self.hw.data[-1] ^= 1
            return bytes(self.hw.data[address:address+length])
        with patch.object(self.hw,"read_flash",side_effect=changed),patch.object(Path,"open") as opened:
            with self.assertRaises(j.Stop):
                tr.capture(self.plan,self,lambda t:True)
            self.assertFalse(opened.called)
        self.assertFalse(self.hw.writes)

    def test_stage_with_in_memory_journal(self):
        from io import BytesIO
        class File(BytesIO):
            def fileno(self):
                return -1
        class Grant:
            def consume(self,request):
                self.record = st.Receipt(request,1)
                return self.record
            def reread(self,seq):
                return self.record
        # Keep the real reserve/issue/reload/settle path. Replace only file I/O.
        fake = SimpleNamespace(stat=lambda:SimpleNamespace(st_ino=1,st_dev=1))
        self.store = j.Store("fake-log","fake-anchor",f.inventory(1,self.target.board,self.images),self.images)
        self.store.paths = (fake,fake)
        self.store._anchor,self.store._data = File(),File()
        self.store._usable = True
        with patch.object(j.os,"fsync"),patch.object(j.os,"fstat",return_value=fake.stat()):
            self.store._commit(b"H",self.store.manifest,initial=True)
            with self.writable() as memory:
                row = st.execute(self.store,memory,Grant(),self.kit,b"\xff"*f.SIZE)
                self.assertEqual(row,"P0.1")
                self.assertEqual(self.hw.data[0x8000:0x8c00],self.images[0])
                self.assertEqual(self.hw.data[0x8c00:0x9000],b"\xff"*1024)

class EsptoolContract(unittest.TestCase):
    """Installed Python loader, fake stream only. No serial constructor or commands."""

    def test_official_stub_and_high_word(self):
        from esptool.targets.esp32s3 import ESP32S3ROM, ESP32S3StubLoader
        from hashlib import md5
        rom = object.__new__(ESP32S3ROM)
        rom.cache = dict(usb_vid=0x1234,usb_pid=0x5678)
        rom._trace_enabled = rom.secure_download_mode = False
        rom._port = SimpleNamespace(is_open=True,exclusive=True,port="COM91",baudrate=115200,
                                    flushInput=lambda:None,timeout=3)
        self.assertTrue(tr._pinned(rom).text)
        stub = ESP32S3StubLoader(rom)
        stub.get_secure_boot_enabled = lambda:0
        stub.get_flash_encryption_enabled = lambda:False
        stub.flash_type = lambda:1
        with patch.object(r,"_identify") as identify:
            tr._guard(stub,{},Tests.plan,"COM91",lambda t:True)
            identify.assert_called_once()
        raw = b"X"*4096
        from esptool.cmds import DETECTED_FLASH_SIZES
        self.assertEqual(DETECTED_FLASH_SIZES[0x19],"32MB")
        with patch.object(stub,"command") as command:
            stub.change_baud(921600)
            command.assert_called_once_with(stub.ESP_CMDS["CHANGE_BAUDRATE"],pack("<II",921600,115200))
        self.assertEqual(stub._port.baudrate,921600)
        frames = iter([bytearray(raw),bytearray(md5(raw).digest())])
        stub.read = lambda:next(frames)
        stub.write = lambda data:None
        packets = []
        stub.check_command = lambda desc,op,data,**kw:packets.append((op,data))
        value = stub.read_flash(f.SIZE-4096,4096)
        self.assertIs(type(value),bytes)
        self.assertEqual(value,raw)
        self.assertEqual(unpack_from("<IIII",packets.pop()[1]),(0x1fff000,4096,4096,64))
        stub.flash_set_parameters(f.SIZE)
        self.assertEqual(unpack_from("<IIIIII",packets.pop()[1]),(0,f.SIZE,65536,4096,256,65535))
        stub.FLASH_WRITE_SIZE = f.PAGE
        self.assertEqual(stub.flash_begin(4096,0x8000),1)
        self.assertEqual(unpack_from("<IIIII",packets.pop()[1]),(4096,1,4096,0x8000,0))
