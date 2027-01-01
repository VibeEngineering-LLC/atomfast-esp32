"""Synthetic, no serial access. Retain durable fixtures under F1_TEST_ROOT."""
from dataclasses import replace
import os
from pathlib import Path
from io import BytesIO
from unittest.mock import patch
from f1_observe import Session
from struct import pack
import unittest
from uuid import uuid4

import f1_inspect as x
from f1_install import digest, identity
from f1_start import Grant
from f1_journal import Stop

PAIR = identity(b"BOARD1",bytes([5])*24,bytes([7])*24,bytes([3])*16)
W = b"W"*32
G = Grant(13,b"BOARD1",PAIR[64:88],W,0,2)
RAW = x.Raw(5,1,7,1,1,1,1,1000,bytes.fromhex("000000803f0000003f080050fe"))
EMPTY = x.History(G,PAIR,1,((1,0),(2,0)),None)
FULL = replace(EMPTY,grant=replace(G,boot=3),boot=2,raw=RAW)


class Reader:
    def __init__(self,h):
        self.h = h
        self.plan = x.reconstruct(h)
        self.saved = None
        self.sent = []
        self.clock = [500000,500001,999999,1000000,5000000,5000001,5100000,6000000]
        self.fail = ""
        self.passes = []

    def authorize(self,h):
        return x.Rights(h,True,True,True,self.fail!="fallback",True)

    def survey(self):
        return x.Edge(G.board,W,W,W,self.plan.current,True,True)

    def read(self,n):
        self.passes.append(n)
        p = self.plan.image
        if n == 2 and self.fail == "changed":
            at = x._at(3008)+64+160
            p = p[:at]+bytes([p[at]^1])+p[at+1:]
        return p,digest(p)

    def spend(self,ticket):
        if self.saved is not None:
            raise Stop("used")
        self.saved = ticket

    def reread(self):
        return self.saved if self.fail != "rollback" else None

    def launch(self):
        assert self.saved is not None
        return self.clock.pop(0)

    def receive(self,n,end):
        if n == 8:
            data = b"GET-OBS\0"
        elif n == 125:
            data = b"BASE-W"+self.sent[0]
        else:
            k = 4-len(self.clock)
            g = self.plan.generation
            data = (b"BASE-C"+self.sent[0][:70]+pack("<QQBQ",g+int(k>1),g+1,k,
                    int(bool(self.h.raw)))+digest(self.plan.next_root))
        if self.fail in (str(n),str(len(self.clock))+"left"):
            data = data[:-1]+bytes([data[-1]^1])
        return data,self.clock.pop(0)

    def send(self,data,end):
        self.sent.append(data)
        return self.clock.pop(0)

    def intact(self):
        return True


class TestProjection(unittest.TestCase):
    def test_originals(self):
        for h in EMPTY,FULL:
            plan = x.reconstruct(h)
            self.assertEqual(len(plan.image),23337728)
            self.assertEqual(plan.generation,5 if h.raw else 2)
            self.assertEqual(plan.image[:4],b"F1B1")
            self.assertEqual(plan.next_root[1528],h.boot+1)

    def test_rust_fixture_and_receiver(self):
        plan = x.reconstruct(FULL)
        # Independent Rust seed(true,true), f1_registered_tests.rs.
        self.assertEqual(digest(plan.image).hex(),
                         "374f013475e137aa76c563a19c4474c919c523e7621f2fe250da9055f8e425f2")
        self.assertEqual(digest(plan.next_root).hex(),
                         "13c1aa2ebdbada9a63c2cc0dee1a51e4d2c838df59ebe19bb0b5d83af775f3c9")
        s = Session(G.trial,G.instance,FULL.grant.boot,6,RAW.device,1,8,RAW.source)
        receiver = x.f1_events.RawReceiver(".",s,(),board=G.board,baseline=plan.baseline)
        self.assertEqual(receiver.chain.positions,1)

    def test_missing_proof(self):
        for h in (replace(FULL,raw=replace(RAW,payload=b"")),replace(FULL,settings=((0,0),(0,0))),
                  replace(EMPTY,grant=replace(G,mode=2)),replace(EMPTY,boot=0)):
            with self.assertRaises(Stop):
                x.reconstruct(h)



class TestExchange(unittest.TestCase):
    def run_reader(self,r):
        saved = {}
        def save(path,data):
            self.assertNotIn(path,saved)
            saved[path] = data
        with patch.object(Path,"mkdir"), patch.object(Path,"open",return_value=BytesIO()), \
                patch.object(Path,"read_bytes",lambda path:saved[path]), \
                patch.object(x,"_save",save), patch.object(x,"_append",lambda f,b:f.write(b)):
            return x.inspect(Path("memory"),r.h,r)

    @unittest.skipUnless(os.environ.get("F1_TEST_ROOT"),"retained evidence directory required")
    def test_durable(self):
        path = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        result = x.inspect(path,FULL,Reader(FULL))
        self.assertEqual(result.generation,6)
        self.assertTrue((path/"exchange.bin").read_bytes().endswith(b"DONE"))

    def test_success(self):
        for h in EMPTY,FULL:
            r = Reader(h)
            result = self.run_reader(r)
            self.assertEqual(r.passes,[1,2])
            self.assertEqual([len(p) for p in r.sent],[119,125])
            self.assertEqual(r.sent[1],b"BASE-A"+r.sent[0])
            self.assertEqual(result.generation,r.plan.generation+1)
            self.assertEqual(result.baseline is not None,h is FULL)
            with self.assertRaises(Stop):
                self.run_reader(r)
            self.assertEqual(len(r.sent),2)

    def test_reject(self):
        for failure,count in (("fallback",0),("changed",0),("rollback",0),("8",0),("125",1),
                              ("3left",2),("2left",2),("1left",2)):
            with self.subTest(failure):
                r = Reader(replace(FULL,raw=(RAW,)*22) if failure=="changed" else EMPTY)
                r.fail = failure
                with self.assertRaises(Stop):
                    self.run_reader(r)
                self.assertEqual(len(r.sent),count)

    def test_late(self):
        for index in (0,2,4,7):
            r = Reader(EMPTY)
            r.clock[index] += 1
            with self.assertRaises(Stop):
                self.run_reader(r)



class TestWire(unittest.TestCase):
    def test_frames(self):
        from f1_inspect_wire import frames, EDGE
        from f1_wire import _Wire
        reader = Reader(EMPTY)
        image = reader.plan.image
        edge = reader.survey()
        class Stream(BytesIO):
            is_open = True
            baudrate,bytesize,parity,stopbits = 115200,8,"N",1
            xonxoff = rtscts = dsrdtr = False
            @property
            def in_waiting(self):
                return len(self.getbuffer())-self.tell()

        def packet(n):
            e = EDGE.pack(b"F1EDGE1\0",n,G.board,W,W,W,digest(edge.current),1,1)
            return e+image+digest(image)+e

        first,second = packet(1),packet(2)
        def receive(data):
            return frames(_Wire(Stream(data),lambda:5),edge,lambda:True)
        self.assertEqual(receive(first+second)[1][0],image)
        for bad in (second,first+first,first+second[:-1],first+second+b"!",
                    first[:20]+b"0"+first[21:]):
            with self.assertRaises(Stop):
                receive(bad)


class TestMany(unittest.TestCase):
    def test_page_and_status_rollover(self):
        for n in (2,22,65,1009):
            records = tuple(replace(RAW,time_us=1000+i*2_000_000) for i in range(n))
            p = x.reconstruct(replace(FULL,raw=records))
            self.assertEqual(p.generation,3+2*n)
            self.assertEqual(p.baseline.positions,n)
            self.assertEqual(p.image[x._at(3008+(n-1)//21)+4],1)
            self.assertEqual(p.image[x._at(3009+(n-1)//21)+4],0)
            self.assertEqual(p.image[x._at(38)+64:x._at(38)+4160],p.baseline.page[-1])
            self.assertEqual(p.image[x._at(7913)+4],1 if n%3==1 else 2)




class TestHandoff(unittest.TestCase):
    def test_one_launch(self):
        from contextlib import contextmanager
        from types import SimpleNamespace
        from unittest.mock import Mock
        from test_f1_modes import Serial
        from test_f1_transport import Fake
        import f1_inspect_wire as w
        m,r = w.m,w.r
        t = m.Target(G.board,b"COM91",bytes(5),m.f.SIZE,b"C"*32)
        kit = m.Kit(t,7,b"M"*32,m.f.BLANK_HASH,b"A"*32,b"R"*32,b"S"*32)
        usb = r.Usb(r"USB\VID_10C4&PID_EA60\SYNTH",r"\Device\Fake")
        mode = m.Plan(kit,usb,b"E"*32,b"J"*32)
        rom = Fake(b"")
        rom.IS_STUB = False
        plan = r.Plan(t,usb,rom.jedec,Path("synthetic"),b"A"*32,b"B"*32,b"C"*32)
        access = w.Access(plan,mode,EMPTY,b"R"*32)
        reader = Reader(EMPTY)
        class Ram(Serial):
            def read(self,n):
                return self.buffer.read(n)

        @contextmanager
        def opened(port,device):
            s = Ram()
            s.port = port
            s.open()
            rom._port = s
            try:
                yield rom,{25:"32MB"}
            finally:
                s.close()

        def start(rom,plan):
            data = BytesIO()
            for n in (1,2):
                e = w.EDGE.pack(b"F1EDGE1\0",n,G.board,W,W,W,digest(reader.plan.current),1,1)
                data.write(e)
                data.write(reader.plan.image)
                data.write(digest(reader.plan.image))
                data.write(e)
            data.seek(0)
            rom._port.buffer = data
            return rom._port

        owner = Mock()
        grants = []
        def consume(p,nonce):
            if len(grants)==2:
                raise Stop("spent")
            self.assertEqual(p,access if not grants else w.Start(access,reader.saved))
            grants.append(r.Permit(p,nonce,len(grants)+1))
            return grants[-1]

        owner.consume.side_effect = consume
        owner.reread.side_effect = lambda n:grants[n-1]
        owner.authorize.return_value = reader.authorize(EMPTY)
        owner.custody.return_value = True
        owner.spend.side_effect = lambda p:reader.spend(p.ticket)
        owner.read_ticket.side_effect = reader.reread
        clock = [1000]
        class Boot(Serial):
            out_waiting = 0
            def write(self,data):
                reader.sent.append(data)
                return len(data)
            def read(self,n):
                data,at = reader.receive(n,0)
                clock[0] = 1000+at
                return data

        reader.clock = [1,500001,600000,700000,800000]
        boot = Boot()
        saved = {}
        for obj,name,value in ((r,"_rom",opened),(r,"_usb_matches",lambda *a:True),
                               (m,"_serial",lambda:boot),(m,"sleep",lambda n:None),
                               (m,"now_us",lambda:1000),(w,"now_us",lambda:clock[0]),
                               (Path,"mkdir",lambda path:None),
                               (Path,"open",lambda *a,**kw:BytesIO()),
                               (Path,"read_bytes",lambda p:saved[p]),
                               (x,"_save",lambda p,b:saved.update({p:b})),
                               (x,"_append",lambda f,b:f.write(b))):
            self.enterContext(patch.object(obj,name,value))
        loader = SimpleNamespace(sha256=access.reader_sha256,start=start)
        self.assertEqual(w.run(Path("missing"),access,owner,loader).generation,3)
        with self.assertRaises(Stop):
            w.run(Path("missing"),access,owner,loader)
        self.assertEqual(boot.events.count("open"),1)
        self.assertEqual(boot.events.count("close"),1)
        self.assertEqual(len(grants),2)
        self.assertEqual((rom.writes,rom.addresses,rom.IS_STUB),([],[],False))


class TestAP(unittest.TestCase):
    run_reader = TestExchange.run_reader
    def test_separate_approval(self):
        ap = replace(EMPTY,grant=replace(G,mode=1),settings=((1,0),(2,1)))
        with self.assertRaises(Stop):
            x.reconstruct(ap)
        h = replace(ap,ap=x.ApFixture(2,1,1234,b"P"*32))
        r = Reader(h)
        self.assertEqual(self.run_reader(r).grant.mode,1)
        self.assertEqual(r.sent[0][110],1)
        for bad in (replace(h,raw=RAW),replace(h,ap=replace(h.ap,selected=2)),
                    replace(h,ap=replace(h.ap,evidence=bytes(32)))):
            with self.assertRaises(Stop):
                x.reconstruct(bad)



class TestRoutes(unittest.TestCase):
    def test_receiver_rebuilds_stream_numbers(self):
        second = replace(RAW,device=6,source=2,dictionary=2,connection=8)
        for rows,seq in (((RAW,)*22,{1:22}),((RAW,second),{1:1,0x80000002:1})):
            p = x.reconstruct(replace(FULL,raw=rows))
            s = Session(G.trial,G.instance,3,p.generation+1,5,1,1,1)
            rec = x.f1_events.RawReceiver(".",s,(),board=G.board,baseline=p.baseline)
            self.assertEqual(rec.chain.sequences,seq)
            self.assertEqual(rec.chain.order,len(rows))
