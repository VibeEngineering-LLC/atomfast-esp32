"""Offline AFO1 single-session page tests."""
import json
import os
from pathlib import Path
from struct import pack_into
import unittest
from unittest.mock import patch
from uuid import uuid4

import f1_observe as obs


def seal(p):
    p[108:112] = bytes(4)
    p[108:112] = obs.crc(p)
    return bytes(p)


def page():
    p = bytearray(640)
    pack_into("<4sHH24s9QIIQQ",p,0,b"AFO1",1,1,b"I"*24,1,1,1,1,2,2,20,0,1,0,0,1,19)
    pack_into("<9Q",p,128,1,1,2,1,10,11,12,13,14)
    pack_into("<IIHBBIII",p,232,53,0,53,1,0,0,0,9)
    p[256:288] = obs.UUIDS
    pack_into("<HBBH",p,288,2,1,0,13)
    return seal(p)


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "explicit retained evidence directory")
class Pages(unittest.TestCase):
    def receiver(self):
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        return self.enterContext(obs.Receiver(root,obs.Session(3,b"I"*24,1,2,11,12,13,14)))

    def test_save_before_advancing(self):
        r = self.receiver()
        self.assertEqual(r.ingest(page(),20,21),1)
        self.assertEqual((r.path/"pages.bin").read_bytes(),page().ljust(32768,b"\0"))
        cell = (r.path/"log.bin").read_bytes()
        self.assertEqual(cell[:6],b"F1O1\x05\x01")
        self.assertEqual(len(cell),1024)
        self.assertEqual(cell[96:128],obs.digest(cell[:96]+cell[128:]))
        detail = json.loads(cell[128:].rstrip(b"\0"))
        self.assertEqual(detail["cursor"],1)
        self.assertEqual(detail["length"],640)
        self.assertEqual(r.ingest(page(),22,23),1)

    def test_invalid_or_skipped(self):
        r = self.receiver()
        data = page()
        for invalid in (data[:-1],data+b"!",data[:-1]+b"!"):
            with self.assertRaises(obs.Stop):
                r.ingest(invalid,19,20)
            self.assertEqual(r.cursor,0)
        for offset in (8,32,40,56,88,104,112,128,152,168,184,192,242,256,292,500):
            bad = bytearray(data)
            bad[offset] ^= 1
            with self.subTest(offset=offset), self.assertRaises(obs.Stop):
                r.ingest(seal(bad),20,21)
            self.assertEqual(r.cursor,0)

    def test_torn_write(self):
        r = self.receiver()
        with patch.object(obs.os,"fsync",side_effect=OSError("interrupted")):
            with self.assertRaises(OSError):
                r.ingest(page(),20,21)
        self.assertEqual(r.cursor,0)
        with self.assertRaises(obs.Stop):
            r.ingest(page(),21,22)

    @unittest.skipUnless(os.environ.get("F1_AFO1"), "Rust fixture directory")
    def test_rust(self):
        base = Path(os.environ["F1_AFO1"])
        normal = (base/"afo1.bin").read_bytes()
        gap = (base/"afo1-gap.bin").read_bytes()
        session = obs.Session(3,b"I"*24,1,2,7,8,9,11)
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        with obs.Receiver(root,session) as r:
            self.assertEqual(r.ingest(normal,0,1),len(normal[128:])//512)
            self.assertEqual((r.cursor,r.inputs),(6,3))
            self.assertFalse(r.pending)
            self.assertEqual((root/"pages.bin").read_bytes()[:len(normal)],normal)
            with self.assertRaises(obs.Stop):
                r.ingest(gap,2,3)
            self.assertEqual(r.cursor,6)


def frame(seq,gen,n,when,kind,flags,body=b"",code=0):
    p = bytearray(512)
    pack_into("<5Q",p,0,seq,seq,gen,n,when)
    if kind in (1,2,3):
        pack_into("<4Q",p,40,11,12,13,14)
    if kind in (2,3):
        pack_into("<3QII",p,72,1,1,1,1,1)
        p[115] = 1
    if kind == 6:
        pack_into("<Q",p,40,11)
        pack_into("<Q",p,64,14)
        pack_into("<I",p,96,1)
    pack_into("<IIHB",p,104,len(body),0,len(body),kind)
    pack_into("<III",p,116,code,41 if kind == 3 else 0,flags)
    p[128:128+len(body)] = body
    return p


def flow():
    prefix = bytearray(128)
    pack_into("<QQ",prefix,0,1,1)
    pack_into("<QQ",prefix,40,14,1)
    pack_into("<II",prefix,120,1,1)
    source = bytearray(56)
    pack_into("<5Q",source,0,11,14,1,1,1)
    raw = bytearray(192)
    pack_into("<24sB3xIII4Q",raw,0,b"I"*24,1,1,1,1,1,1,1,10)
    pack_into("<Q5xBH",raw,80,1,1,64)
    pack_into("<QQ",raw,112,1,14)
    afm = bytearray(4096)
    pack_into("<4sH42xQHH",afm,0,b"AFM1",1,3,1,192)
    afm[64:256] = raw
    afm[60:64] = obs.crc(afm)
    back = bytearray(320)
    for i in (0,1):
        root = bytearray(4096)
        pack_into("<4sBBH24sQH4sHIHBB",root,0,b"M1RT",1,1-i,1,b"I"*24,3+i,
                  0,afm[60:64],65535,0,1,0,1)
        root[60:64] = obs.crc(root)
        back[i*64:i*64+64] = root[:64]
    back[128:192] = obs.digest(bytes(4032))*2
    back[192:256] = obs.digest(afm)*2
    return [bytearray(page()[128:]),frame(2,3,0,11,6,40,prefix+source,1),
            frame(3,3,1,12,3,79,prefix+raw),frame(4,4,0,13,9,104,back,1),
            frame(5,4,1,14,2,11)]


def packet(parts,after=0,gen=4,highest=1,when=20):
    count = len(parts)
    end = after+count
    p = bytearray(128)
    pack_into("<4sHH24s9QIIQQ",p,0,b"AFO1",1,count,b"I"*24,1,1,end,
              after+1 if count else 0,gen,gen,when,0,highest,0,0,end,when)
    return seal(p+b"".join(parts))


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "explicit retained evidence directory")
class Publications(unittest.TestCase):
    def receiver(self,data=bytes(13)):
        import f1_events as ev
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        session = obs.Session(3,b"I"*24,1,2,11,12,13,14)
        return self.enterContext(ev.RawReceiver(root,session,(ev.Observed(1,data),)))

    def test_whole_and_split(self):
        p = flow()
        r = self.receiver()
        self.assertEqual(r.ingest(packet(p[:2]),0,1),2)
        self.assertEqual(r.generation,2)
        self.assertEqual(r.ingest(packet(p[2:],2,when=30),2,3),5)
        self.assertEqual(r.generation,4)
        self.assertFalse(r.complete)
        self.assertEqual(r.ingest(packet([],5,when=40),4,5),5)
        self.assertTrue(r.complete)
        self.assertEqual((r.path/"check.bin").stat().st_size,5*1024)

    def test_mismatch_and_missing_publication(self):
        for index,offset in ((1,168),(1,272),(2,227),(2,352),(2,120),(3,320),(4,72)):
            p = flow()
            p[index][offset] ^= 1
            r = self.receiver()
            with self.subTest(index=index,offset=offset), self.assertRaises(obs.Stop):
                r.ingest(packet(p),0,1)
            self.assertFalse(r.complete)
            self.assertEqual(r.cursor,0)
        with self.assertRaises(obs.Stop):
            self.receiver(b"X"*13).ingest(packet(flow()),0,1)
        p = [flow()[0],frame(2,2,1,10,2,11)]
        with self.assertRaises(obs.Stop):
            self.receiver().ingest(packet(p,gen=2),0,1)

    @unittest.skipUnless(os.environ.get("F1_AFO1"),"Rust fixture directory")
    def test_rust_raw(self):
        import f1_events as ev
        packet_bytes = (Path(os.environ["F1_AFO1"])/"afo1-flow.bin").read_bytes()
        session = obs.Session(3,bytes([5])*24,1,2,0x010203040506,1,1,1)
        observations = (ev.Observed(1,bytes.fromhex("00eeeee13c077aba3d26004019")),)
        for board in (bytes([2])*6,b"OTHER1"):
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            with ev.RawReceiver(root,session,observations,board=board) as r:
                if board == b"OTHER1":
                    with self.assertRaises(obs.Stop):
                        r.ingest(packet_bytes,0,1)
                    continue
                self.assertEqual(r.ingest(packet_bytes,0,1),5)
                self.assertEqual(r.generation,4)
                self.assertFalse(r.pending)
                self.assertFalse(r.complete)
                self.assertEqual(r.ingest(packet_bytes,1,2),5)
                self.assertEqual((r.path/"check.bin").stat().st_size,5*1024)

    def test_explained_gap(self):
        r = self.receiver()
        x = frame(1,0,0,0,7,8,bytes(16),2)
        x[128:144] = (1).to_bytes(8,"little")*2
        p = bytearray(packet([x],gen=2,highest=0))
        p[88],p[104] = 1,4
        with self.assertRaisesRegex(obs.Stop,"cancelled 1..1"):
            r.ingest(seal(p),2,3)
        self.assertEqual(r.gap[:3],(1,2,3))
        self.assertFalse(r.active)
        self.assertEqual(r.cursor,0)
        self.assertIn(b"cancelled 1..1",(r.path/"log.bin").read_bytes())

    @unittest.skipUnless(os.environ.get("F1_AFO1"),"Rust fixture directory")
    def test_rust_diagnostics(self):
        import f1_events as ev
        base = Path(os.environ["F1_AFO1"])
        record = (base/"afo1-flow.bin").read_bytes()
        rejects = (base/"afo1-rejected.bin").read_bytes()
        fourth = (base/"afo1-descriptor-4.bin").read_bytes()
        session = obs.Session(3,bytes([5])*24,1,2,0x010203040506,1,1,1)
        observations = (ev.Observed(1,bytes.fromhex("00eeeee13c077aba3d26004019")),
                        ev.Observed(2,bytes(12)),ev.Observed(3,bytes(14)))
        for baseline in (None,bytes(len(fourth)),fourth):
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            with ev.RawReceiver(root,session,observations,board=bytes([2])*6,
                                descriptors={4:baseline}) as r:
                self.assertEqual(r.ingest(record,0,1),5)
                if baseline != fourth:
                    with self.assertRaises(obs.Stop):
                        r.ingest(rejects,2,3)
                    self.assertEqual(r.cursor,5)
                    continue
                self.assertEqual(r.ingest(rejects,2,3),11)
                self.assertEqual(r.generation,6)
                self.assertEqual(r.chain.descriptor,(base/"afo1-descriptor-6.bin").read_bytes())
                empty = bytearray(packet([],11,6,3,1050000))
                empty[8:32] = session.instance
                self.assertEqual(r.ingest(seal(empty),4,5),11)
                self.assertTrue(r.complete)

    @unittest.skipUnless(os.environ.get("F1_AFO1"),"Rust fixture directory")
    def test_rust_reconnect(self):
        import f1_events as ev
        base = Path(os.environ["F1_AFO1"])
        parts = [(base/("afo1-"+name+".bin")).read_bytes()
                 for name in ("flow","rejected","reconnect")]
        s = obs.Session(3,bytes([5])*24,1,2,0x010203040506,1,1,1)
        other = ev.Route(s.device,1,9,1,1)
        entries = (ev.Observed(1,bytes.fromhex("00eeeee13c077aba3d26004019")),
                   ev.Observed(2,bytes(12)),ev.Observed(3,bytes(14)),
                   ev.Observed(4,bytes.fromhex("00eeeee13c077aba3d2a004019"),other))
        root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        with ev.RawReceiver(root,s,entries,board=bytes([2])*6,
                            descriptors={4:(base/"afo1-descriptor-4.bin").read_bytes()}) as r:
            for i,part in enumerate(parts):
                r.ingest(part,i,i+1)
            self.assertEqual((r.cursor,r.generation,r.chain.order),(17,10,4))
            self.assertEqual(r.chain.sequences,{1:2,8:2})
            empty = bytearray(packet([],17,10,4,48000000))
            empty[8:32] = s.instance
            r.ingest(seal(empty),4,5)
            self.assertTrue(r.complete)

    def test_two_streams_and_equal_seq(self):
        import f1_events as ev
        p = flow()
        second = flow()
        for i,e in enumerate(second):
            pack_into("<QQQ",e,0,6+i,6+i,(4,5,5,6,6)[i])
            pack_into("<Q",e,32,20+i)
            if i in (0,2,4):
                pack_into("<Q",e,24,2)
                pack_into("<4Q",e,40,21,22,23,24)
            if i in (2,4):
                pack_into("<Q",e,80,2)
                pack_into("<I",e,96,2)
            if i in (1,2):
                pack_into("<Q",e,168,24)
                pack_into("<I",e,248,2)
        pack_into("<Q",second[1],40,21)
        pack_into("<Q",second[1],64,24)
        pack_into("<I",second[1],96,2)
        pack_into("<QQ",second[1],256,21,24)
        pack_into("<II",second[2],284,2,2)
        pack_into("<QQQ",second[2],304,2,1,20)
        pack_into("<QQ",second[2],368,2,24)
        page2 = bytearray(4096)
        pack_into("<4sH42xQHH",page2,0,b"AFM1",1,5,2,192)
        page2[64:448] = p[2][256:448]+second[2][256:448]
        page2[60:64] = obs.crc(page2)
        for i in (0,1):
            at = 128+64*i
            pack_into("<QH4s",second[3],at+32,5+i,0,page2[60:64])
            second[3][at+60:at+64] = obs.crc(second[3][at:at+60]+bytes(4036))
        second[3][320:384] = obs.digest(page2)*2
        s = obs.Session(3,b"I"*24,1,2,11,12,13,14)
        def receive(stream):
            observed = (ev.Observed(1,bytes(13)),ev.Observed(2,bytes(13),ev.Route(21,22,23,24,stream)))
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            return self.enterContext(ev.RawReceiver(root,s,observed))
        with self.assertRaises(obs.Stop):
            receive(1)
        r = receive(2)
        self.assertEqual(r.ingest(packet(p+second,gen=6,highest=2,when=30),0,1),10)
        self.assertEqual(r.chain.sequences,{1:1,2:1})
        self.assertEqual(r.chain.order,2)
        checks = (r.path/"check.bin").read_bytes()
        self.assertEqual(checks[9*1024+32:9*1024+48],
                         (23).to_bytes(8,"little")+(24).to_bytes(8,"little"))
        second[4][96] = 1
        with self.assertRaises(obs.Stop):
            receive(2).ingest(packet(p+second,gen=6,highest=2,when=30),0,1)

    def test_baseline_links_first_page(self):
        import f1_events as ev
        p = flow()
        page1 = bytearray(4096)
        pack_into("<4sH42xQHH",page1,0,b"AFM1",1,3,1,192)
        page1[64:256] = p[2][256:448]
        page1[60:64] = obs.crc(page1)
        s = obs.Session(3,b"I"*24,2,5,11,12,13,14)
        for entry in (bytes(page1),bytes(4096)):
            baseline = ev.Baseline(1,entry,bytes(p[1][128:312]),None)
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            if entry == bytes(4096):
                with self.assertRaises(obs.Stop):
                    ev.RawReceiver(root,s,(),baseline=baseline)
            else:
                with ev.RawReceiver(root,s,(),baseline=baseline) as r:
                    self.assertEqual((r.chain.order,r.chain.session),(1,1))
                    self.assertEqual(r.chain.sequences,{1:1})

    def test_many_previous_raw(self):
        import f1_events as ev
        p = flow()
        s = obs.Session(3,b"I"*24,2,48,11,12,13,14)
        sources = {1:bytes(p[1][128:312])}
        other = bytearray(sources[1])
        pack_into("<QQ",other,0,2,1)
        pack_into("<Q",other,40,24)
        pack_into("<I",other,120,2)
        pack_into("<5Q",other,128,21,24,1,2,1)
        sources[2] = bytes(other)
        pages = []
        for n in range(1,23):
            logical,j = divmod(n-1,21)
            if j==0:
                pg = bytearray(4096)
                pack_into("<4sH26xQ",pg,0,b"AFM1",1,logical)
            slot = bytearray(p[2][256:448])
            i = 1+(n-1)%2
            pack_into("<III4Q",slot,28,i,1 if i==1 else 0x80000002,1,(n+1)//2,n,1,10*n)
            pack_into("<QQ",slot,112,n,14 if i==1 else 24)
            pg[64+j*192:256+j*192] = slot
            if j==20 or n==22:
                pack_into("<QHH",pg,48,1+2*n,j+1,192)
                pg[60:64] = obs.crc(pg)
                pages.append(bytes(pg))
        b = ev.Baseline(22,tuple(pages),sources,None)
        r = ev.RawReceiver(".",s,(),baseline=b)
        self.assertEqual((r.chain.session,r.chain.order,r.chain.positions),(22,22,22))
        self.assertEqual(r.chain.sequences,{1:11,0x80000002:11})
        with self.assertRaises(obs.Stop):
            ev.RawReceiver(".",s,(),baseline=ev.Baseline(22,tuple(reversed(pages)),sources,None))
        with self.assertRaises(obs.Stop):
            ev.RawReceiver(".",s,(),baseline=ev.Baseline(22,tuple(pages),{1:sources[1]},None))

    @unittest.skipUnless(os.environ.get("F1_AFO1"),"Rust fixture directory")
    def test_rust_second_stream(self):
        import f1_events as ev
        d = Path(os.environ["F1_AFO1"])
        first = (d/"afo1-first-page.bin").read_bytes()
        source = (d/"afo1-first-source.bin").read_bytes()
        opening = (d/"afo1-opening.bin").read_bytes()
        second = (d/"afo1-second.bin").read_bytes()
        s = obs.Session(3,bytes([1])*24,2,6,0x060504030201,2,1,2)
        route = ev.Route(s.device,s.selection,s.connection,s.source,0x80000002)
        entries = (ev.Observed(1,bytes.fromhex("00eeeee13c077aba3d26004019"),route),)
        for event in (opening,None):
            root = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
            with ev.RawReceiver(root,s,entries,board=bytes([2])*6,
                                baseline=ev.Baseline(1,first,source,None,event)) as r:
                if event is None:
                    with self.assertRaises(obs.Stop):
                        r.ingest(second,0,1)
                    continue
                self.assertEqual(r.ingest(second,0,1),6)
                self.assertEqual(r.chain.sequences,{1:1,0x80000002:1,8:2})
                self.assertEqual((r.chain.order,r.generation),(4,9))
