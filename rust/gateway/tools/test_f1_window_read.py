"""F02 READ_FLASH. Synthetic frames only, no port discovery or serial connection."""
from hashlib import md5
from struct import pack, unpack
import unittest

from f1_install import SIZE
from f1_journal import Stop
from f1_window_read import read_window


class Stub:
    IS_STUB = True
    ESP_CMDS = {"READ_FLASH":0xd2}
    CHIP_NAME = "ESP32-S3"

    def __init__(self, fault=None):
        self.fault = fault
        self.commands = []
        self.acks = []
        self.wait = None
        self.left = 0

    def check_command(self, name, command, body):
        assert self.left==0 and self.wait is None
        self.commands.append((command,body))
        at,n,block,maximum = unpack("<IIII",body)
        assert (command,block,maximum)==(0xd2,1024,1)
        self.data = bytes((at+i)%256 for i in range(n))
        self.left = n

    def read(self):
        assert self.wait is None
        if self.left:
            at = len(self.data)-self.left
            chunk = self.data[at:at+1024]
            self.left -= len(chunk)
            self.wait = len(self.data)-self.left
            if self.fault=="short":
                return chunk[:-1]
            if self.fault=="long":
                return chunk+b"!"
            if self.fault=="timeout":
                raise TimeoutError()
            if self.fault=="changed":
                return bytes([chunk[0]^1])+chunk[1:]
            return bytearray(chunk)
        digest = md5(self.data).digest()
        return digest[:-1] if self.fault=="digest" else digest

    def write(self,frame):
        assert frame == pack("<I",self.wait)
        self.acks.append(self.wait)
        if self.fault=="ack":
            raise OSError("no ACK")
        self.wait = None


class Tests(unittest.TestCase):
    def test_window(self):
        for n in (1,1023,1024,1025,65536,65536+1111):
            stub = Stub()
            start = SIZE-n
            self.assertEqual(read_window(stub,start,n),bytes((start+i)%256 for i in range(n)))
            self.assertEqual(stub.commands,[(0xd2,pack("<IIII",start+i,min(65536,n-i),1024,1))
                                          for i in range(0,n,65536)])
            self.assertEqual(stub.acks,[(min(i+1024,n)-1)%65536+1 for i in range(0,n,1024)])

    def test_fault_is_final(self):
        for fault,error,acks in (("short",Stop,0),("long",Stop,0),("changed",Stop,64),
                                 ("digest",Stop,64),("timeout",TimeoutError,0),("ack",OSError,1)):
            with self.subTest(fault):
                stub = Stub(fault)
                with self.assertRaises(error):
                    read_window(stub,11,70000)
                self.assertEqual((len(stub.commands),len(stub.acks)),(1,acks))

    def test_unsupported(self):
        stub = Stub()
        for at,n in ((0,0),(-1,1),(SIZE,1),(SIZE-1,2),(0,True),(1.0,1),(0,-1)):
            with self.assertRaises(Stop):
                read_window(stub,at,n)
        stub.IS_STUB = False
        with self.assertRaises(Stop):
            read_window(stub,0,1)
        self.assertFalse(stub.commands)

    def test_installed_slip(self):
        from esptool.loader import slip_reader
        from esptool.targets.esp32s3 import ESP32S3StubLoader

        def slip(data):
            return b"\xc0"+data.replace(b"\xdb",b"\xdb\xdd").replace(b"\xc0",b"\xdb\xdc")+b"\xc0"

        data = b"\xc0\xdb"*512+b"!"
        request = pack("<BBHIIIII",0,0xd2,16,0,17,len(data),1024,1)
        replies = iter([(request,slip(pack("<BBHIH",1,0xd2,2,0,0))+slip(data[:1024])),
                        (pack("<I",1024),slip(data[1024:])),
                        (pack("<I",1025),slip(md5(data).digest()))])
        class Stream:
            timeout = 3
            buf = b""
            def write(self,frame):
                expected,reply = next(replies)
                self_outer.assertEqual(frame,slip(expected))
                self.buf += reply
                return len(frame)
            def read(self,n):
                first,self.buf = self.buf[:n],self.buf[n:]
                return first
            def inWaiting(self):
                return len(self.buf)
            @property
            def in_waiting(self):
                return len(self.buf)

        self_outer = self
        stub = object.__new__(ESP32S3StubLoader)
        stub._trace_enabled = stub.secure_download_mode = False
        stub._port = Stream()
        stub._slip_reader = slip_reader(stub._port,stub.trace)
        self.assertEqual(read_window(stub,17,len(data)),data)
        self.assertEqual(list(replies),[])
