"""Offline 115200 8N1 wire tests. No port discovery or live serial objects."""
import os
from struct import pack
import unittest

import test_f1_stage as staging
import test_f1_start as boot
import f1_wire as wire
from f1_journal import Stop
from f1_start import registered_root
from f1_install import digest


class Serial:
    baudrate, bytesize, parity, stopbits = 115200, 8, "N", 1
    xonxoff = rtscts = dsrdtr = False
    is_open = True
    out_waiting = 0
    def __init__(self):
        self.time = 0
        self.queue = []
        self.writes = []
        self.fault = ""

    def now(self):
        return self.time

    @property
    def in_waiting(self):
        return len(self.queue[0][1]) if self.queue and self.queue[0][0] <= self.time else 0

    def read(self, count):
        if not self.queue:
            return b""
        due, data = self.queue.pop(0)
        self.time = max(self.time,due)
        if len(data) > count:
            self.queue.insert(0,(due,data[count:]))
        return data[:count]

    def write(self, packet):
        self.writes.append(packet)
        self.time += wire.duration(len(packet))
        if self.fault == "short":
            return len(packet)-1
        return len(packet)


class ServicePort(Serial):
    def __init__(self, service):
        super().__init__()
        self.service = service

    def enter_service(self, kit):
        self.queue.append((100,self.service.start(kit)))
        return self

    def hold(self):
        return self.service.stop()

    def write(self, packet):
        n = super().write(packet)
        if n == len(packet):
            self.queue.append((self.time+5000,self.service.exchange(packet)))
        return n


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "retained service evidence")
class ServiceTests(unittest.TestCase):
    board,images,manifest,original = (staging.Staging.board,staging.Staging.images,
                                      staging.Staging.manifest,staging.Staging.original)

    def test_binary_plan(self):
        staging.Exchange.setUp(self)
        port = ServicePort(self.service)
        self.owner.allowed.extend(("enter-service","S0","enter-service","Q0","S1"))
        for row in ("Q0","S3"):
            link = wire.ServiceLink(port,port.now)
            self.assertEqual(staging.stage.service_step(self.store,self.memory,link,
                                                      self.owner,self.kit,self.original),row)
        self.assertEqual([len(p) for p in port.writes],[256,256,256,8448,256])
        self.assertEqual(self.store.pair,self.service.pair)

    def test_short_write_not_retried(self):
        staging.Exchange.setUp(self)
        port = ServicePort(self.service)
        port.fault = "short"
        self.owner.allowed.append("enter-service")
        with self.assertRaises(Stop):
            staging.stage.service_step(self.store,self.memory,wire.ServiceLink(port,port.now),
                                       self.owner,self.kit,self.original)
        self.assertEqual(len(port.writes),1)
        self.assertFalse(self.memory.in_service)


class BootPort(Serial):
    def boot(self, release):
        self.queue = [(100_000,b"GET-REL\0")]
        return self,self.time

    def write(self,packet):
        n = super().write(packet)
        if len(packet) == 535:
            self.ready = b"READY\0\0\0"+packet[8:128]
            self.params = packet[416:]
            self.queue.append((900_000,b"ENTER\0\0\0"+packet[8:120]+bytes(8)))
        elif packet.startswith(b"ACK-ENT\0"):
            self.queue.append((2_000_000,b"BASE-W"+self.params))
        elif packet.startswith(b"BASE-A"):
            root_hash = digest(registered_root(boot.FirstStart.pair))
            for code,old in ((1,1),(3,2)):
                frame = b"BASE-C"+self.params[:70]+pack("<QQBQ",old,2,code,0)+root_hash
                self.queue.append((3_000_000+code,frame))
            at = 40_000_001 if self.fault == "ready-late" else 6_000_000
            self.queue.append((at,self.ready))
        elif packet.startswith(b"ACK-RDY\0"):
            if self.fault == "ack-late":
                self.time = 40_000_001
            if self.fault == "disconnected":
                raise OSError("disconnected")
        return n


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "retained start evidence")
class BootTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        boot.FirstStart.setUpClass()
        cls.fixture = boot.FirstStart()

    def case(self,name):
        base = self.fixture.root
        for folder in (base,base/"trusted"):
            (folder/name).write_bytes((folder/"base").read_bytes())
        return wire.WireBoot(base/name,base/"trusted"/name,self.fixture.manifest,self.fixture.images)

    def test_durable_activation(self):
        for fault,expected,count in (("normal","W3",4),("ack-late","W3",4),
                                     ("disconnected","W3",4),("ready-late","W2",3)):
            with self.subTest(fault=fault), self.case(fault) as store:
                port = BootPort()
                port.fault = fault
                self.fixture.launch(store)
                if fault == "normal":
                    self.assertEqual(store.run(port,port.now),"W3")
                else:
                    with self.assertRaises((Stop,OSError)):
                        store.run(port,port.now)
                self.assertEqual(store.outcome(),expected)
                self.assertEqual(store.host_ack_complete,fault=="normal")
                self.assertEqual(len(port.writes),count)
                with self.assertRaises(Stop):
                    store.run(port,port.now)
                self.assertEqual(len(port.writes),count)
            base = self.fixture.root
            with wire.WireBoot(base/fault,base/"trusted"/fault,self.fixture.manifest,self.fixture.images) as saved:
                self.assertEqual(saved.outcome(),expected)
                self.assertEqual(saved.host_ack_complete,fault=="normal")

    def test_late_after_persistence_before_ack(self):
        with self.case("delay") as store:
            port = BootPort()
            self.fixture.launch(store)
            def clock():
                if store.ready_saved:
                    return 40_000_001
                return port.time
            with self.assertRaises(Stop):
                store.run(port,clock)
            self.assertEqual(store.outcome(),"W3")
            self.assertFalse(store.host_ack_complete)
            self.assertEqual(len(port.writes),3)
