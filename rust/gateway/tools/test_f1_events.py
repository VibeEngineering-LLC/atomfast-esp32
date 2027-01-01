"""AFO1 corrections, summary fragments, loss proofs. No device access."""
from dataclasses import replace
from pathlib import Path
from struct import pack, pack_into
import unittest

import f1_events as ev
from f1_observe import Session
from f1_journal import Stop


INSTANCE = b"I"*24
AREA = b"L"*24


def anchor():
    return pack("<4Qq3QIIBBBQ24s21x",5,6,1,100,1234,20,300,3,20,4,2,2,1,4,INSTANCE)


def summary():
    b = bytearray(2944)
    pack_into("<4sI24sQ",b,0,b"F1L1",1,AREA,5)
    pack_into("<Q",b,56,1)
    pack_into("<6QII24s",b,80,1,1,1,10,1,10,7,2,INSTANCE)
    b[160:192] = ev.digest(pack("<Q24sIQ24sI",1,INSTANCE,1,2,INSTANCE,8))
    pack_into("<Q",b,192,1)
    pack_into("<Q",b,384,1)
    return bytes(b)


class Evidence(unittest.TestCase):
    def test_time(self):
        a = anchor()
        self.assertEqual(ev.project_time(a,INSTANCE,1,101,4),(1235,1231,1239))
        self.assertEqual(ev.project_time(a,INSTANCE,1,20,4),(1154,1150,1158))
        for bad in (19,300):
            with self.assertRaises(Stop):
                ev.project_time(a,INSTANCE,1,bad,4)
        with self.assertRaises(Stop):
            ev.project_time(a,INSTANCE,2,100,4)
        with self.assertRaises(Stop):
            ev.project_time(a,INSTANCE,1,100,3)
        for i in (74,83,107):
            b = bytearray(a)
            b[i] ^= 1
            with self.assertRaises(Stop):
                ev.project_time(bytes(b),INSTANCE,1,100,4)

    def test_interval_action(self):
        a = ev.interval(1,1,10,1,1,4)
        b = ev.interval(1,1,20,2,1,12)
        c = ev.interval(1,1,30,3,1,20)
        self.assertEqual(ev.update_intervals((a,b),((2,1,a),(1,2,c))),(b,c))
        for actions in (((2,1,b),),((2,1,a),(2,1,a)),((1,1,b),(2,1,a)),((1,4,c),)):
            with self.assertRaises(Stop):
                ev.update_intervals((a,b),actions)

    def test_summary_pair(self):
        first = ev.LossHistory(AREA,INSTANCE)
        current = first.lose(5,1,1,10,1,1,1,4)
        self.assertEqual(current.body,summary())
        pair = current.pair(3,4,5)
        self.assertEqual(len(pair),6144)
        self.assertEqual(pair[128:3072],summary())
        self.assertEqual(pair[3200:3204],b"AFQ1")
        self.assertEqual(pair[3400:3432],ev.digest(current.intervals[0]))
        self.assertEqual(pair[3164:3196],pair[92:124])
        self.assertEqual(pair[60:92],ev.digest(pair[128:3072]))
        self.assertEqual(pair[3132:3164],ev.digest(pair[3200:]))

class Publication(unittest.TestCase):
    def test_fractional_group(self):
        chain = ev._Chain(Session(1,INSTANCE,1,2,7,8,9,11),())
        chain.loss = ev.LossHistory(AREA,INSTANCE)
        chain.bound = 3
        body = bytearray(3072)
        body[16:40] = AREA
        pack_into("<QQ",body,104,1,3)
        pack_into("<I",body,124,16)
        body[128:] = summary()
        pack_into("<Q",body,160,3)
        def fragment(i):
            e = bytearray(512)
            pack_into("<3Q",e,0,i+1,1,3)
            pack_into("<IIHBBIII",e,104,3072,i*384,384,6,0,5,0,32 if not i else 8 if i==7 else 0)
            e[128:] = body[384*i:384*i+384]
            return bytes(e)
        for i in range(7):
            chain.element(fragment(i),i+1,20)
        self.assertEqual(chain.generation,2)
        self.assertFalse(chain.loss.body)
        with self.assertRaises(Stop):
            chain.element(fragment(7),9,20)
        chain.element(fragment(7),8,20)
        self.assertEqual(chain.generation,2)
        self.assertFalse(chain.loss.body)

    def test_delta(self):
        h = ev.LossHistory(AREA,INSTANCE).lose(5,1,1,10,1,1,1,4)
        new = h.lose(7,1,1,20,2,1,2,4)
        head = pack("<IQ24sQ32sB",1,42,AREA,5,ev.digest(new.body),1)
        body = head+new.body[32:160]+new.body[192:256]+bytes([1])
        for at,size in ((256,2),(384,24),(1920,8),(2432,8)):
            body += new.body[at:at+size]
        self.assertEqual(ev.expand_delta(h.body,body),new.body)
        for at in (12,36,44,76,77,240,269,300):
            altered = bytearray(body)
            altered[at] ^= 1
            with self.assertRaises(Stop):
                ev.expand_delta(h.body,bytes(altered))

    def test_rust_replacement(self):
        import os
        from uuid import uuid4
        from test_f1_observe import packet,seal

        if not os.getenv("F1_AFO1") or not os.getenv("F1_TEST_ROOT"):
            self.skipTest("explicit Rust fixture and retained evidence directory")
        s = Session(3,bytes([5])*24,1,2,0x010203040506,1,1,1)
        inputs = (ev.Observed(1,bytes.fromhex("00eeeee13c077aba3d26004019")),
                  ev.Observed(2,bytes.fromhex("00eeeee13c077aba3d27004019")))
        evidence = pack("<4Qq3QIIBBBQ24s21x",3,4,1,2000000,100,0,2000500,2,1,0,2,2,1,2,s.instance)
        control = ev.ClockControl(evidence,1,0,2000500,0)
        def receiver(**overrides):
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            options = dict(area=bytes([21])*24,board=bytes([2])*6,
                           evictions={5:(1,1,1,4)},controls={65:control})
            return ev.RawReceiver(root,s,inputs,**(options|overrides))
        page = (Path(os.environ["F1_AFO1"])/"afo1-replace.bin").read_bytes()
        state = receiver()._verify(page)[0]
        mismatch = (Path(os.environ["F1_AFO1"])/"afo1-mismatch.bin").read_bytes()
        with self.assertRaises(Stop):
            receiver()._verify(mismatch)
        self.assertEqual(state.bounds,{(1,2,2):(100,98,102)})
        self.assertEqual(state.locations,{(1,2,1):0,(1,2,2):1})
        for options in (dict(area=None),dict(evictions={}),dict(controls={}),
                        dict(controls={65:replace(control,epoch=1)})):
            with self.assertRaises(Stop):
                receiver(**options)._verify(page)
        for n,at in ((7,256),(10,8),(14,124),(15,128),(15,164),(16,72),(16,120),
                     (16,172),(17,124),(18,320),(20,288),(21,248),(21,328),(22,320)):
            altered = bytearray(page)
            altered[128+(n-1)*512+at] ^= 1
            with self.subTest(n=n,at=at),self.assertRaises(Stop):
                receiver()._verify(seal(altered))
        # A valid CRC and unchanged reason bits do not prove the loss ordinal.
        altered = bytearray(page)
        start = 128+14*512+128+4+40
        altered[start+40] ^= 8
        pack_into("<I",altered,start+60,ev.crc32(altered[start:start+60]))
        with self.assertRaises(Stop):
            receiver()._verify(seal(altered))
        parts = [page[i:i+512] for i in range(128,len(page),512)]
        def portion(start,end,when):
            p = bytearray(packet(parts[start:end],start,9,2,when))
            p[8:32] = s.instance
            return seal(p)
        with receiver() as r:
            self.assertEqual(r.ingest(portion(0,13,3000000),0,1),13)
            self.assertFalse(r.complete)
            self.assertEqual(r.generation,4)
            self.assertEqual((r.path/"summaries.bin").stat().st_size,0)
            p = portion(13,22,3000001)
            self.assertEqual(r.ingest(p,2,3),22)
            self.assertEqual(r.ingest(p,4,5),22)
            self.assertEqual(r.generation,9)
            self.assertEqual((r.path/"summaries.bin").read_bytes(),state.loss.pair(3,2,16))
            checks = (r.path/"check.bin").read_bytes()
            self.assertEqual(checks[15*1024+240:15*1024+248],pack("<Q",1))
            self.assertEqual(checks[20*1024+232:20*1024+240],pack("<Q",17))
            self.assertFalse(r.complete)
            r.ingest(portion(22,22,4000000),6,7)
            self.assertTrue(r.complete)
        with receiver() as r:
            r.ingest(page,0,1)
            r.summaries.seek(0)
            r.summaries.write(b"!")
            with self.assertRaises(Stop):
                r.ingest(page,2,3)
            self.assertFalse(r.active)
