"""Synthetic independent receiver. Files stay under the assigned test directory."""
from dataclasses import replace
from pathlib import Path
from struct import pack
import os
import unittest
from uuid import uuid4

import f1_input as x
from f1_events import Route
from f1_journal import Stop


A = bytes.fromhex("00eeeee13c077aba3d26004019")
R = Route(7,8,9,11,1)


def event(t,raw=A,**kw):
    return replace(x.Event(9,11,t,t,t,t,raw),**kw)


class Control(unittest.TestCase):
    def test_fields(self):
        value = x.decode(A)
        self.assertEqual((value.flags,value.pulses,value.cps,value.battery,value.temperature),
                         (0,38,19.,64,25))
        self.assertAlmostEqual(value.dose,.02757975)
        self.assertAlmostEqual(value.rate,.09105306)
        self.assertEqual(value.fields,A)
        self.assertEqual(x.decode(bytes(13)).mask,127)
        full = x.decode(bytes(9)+bytes.fromhex("ffff64f6"))
        self.assertEqual((full.cps,full.temperature),(32767.5,-10))
        self.assertIsNone(x.decode(bytes(11)+b"\xff\0").battery)
        for data in [A[:12],A+b"\0",A[:1]+pack("<f",-1)+A[5:]]:
            self.assertIsNone(x.decode(data))
        for rate,ok in (("ffff7944",True),("00007a44",True),("01007a44",False),
                        ("0000807f",False),("0000c07f",False)):
            self.assertEqual(x.decode(A[:5]+bytes.fromhex(rate)+A[9:]) is not None,ok)


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"),"retain evidence")
class Inputs(unittest.TestCase):
    def setUp(self):
        self.path = Path(os.environ["F1_TEST_ROOT"])/uuid4().hex
        self.path.mkdir()
        self.path /= "input.bin"
        self.scope = x.Scope(3,1,(R,),0,1000000,0)

    def save(self,events,raw=False):
        with x.Writer(self.path,self.scope,lambda n,e: True,raw=raw) as w:
            for e in events:
                w.add(e)
        return w.seal

    def test_equal_first_and_duplicate_gap(self):
        items = [event(41),event(42),event(43,kind=2,ref=2),
                 event(44,b"",kind=3,losses=1),event(45,bytes(13),losses=1)]
        seal = self.save(items)
        self.assertEqual(list(x.read(self.path,self.scope,seal)),items)
        self.assertEqual(self.path.stat().st_size,5*1024)
        body = self.path.read_bytes()
        self.assertEqual(body[156:169],A)
        self.assertEqual(body[169:182],A)
        self.assertEqual(body[182:190],pack("<d",19))
        with self.assertRaises(Stop):
            x.observations(self.path,self.scope,seal,self.beats(5))

    def beats(self,count):
        return x.Health(500000,(x.Pulse(0,1,0),x.Pulse(500000,2,count),x.Pulse(1000000,3,count)))

    def test_raw_and_receiver_loss(self):
        items = [event(41),event(42),event(43,kind=2,ref=2),event(44,A[:12])]
        seal = self.save(items,True)
        self.assertFalse(any(self.path.read_bytes()[169:190]))
        out = x.observations(self.path,self.scope,seal,self.beats(4))
        self.assertEqual([i.number for i in out],[1,2,4])
        self.assertEqual(out[2].payload,A[:12])
        self.assertEqual(out[1].route,R)
        for signals in (self.beats(3),x.Health(500000,self.beats(4).pulses[::2]),
                        x.Health(500000,self.beats(4).pulses[:-1])):
            with self.assertRaises(Stop):
                x.observations(self.path,self.scope,seal,signals)

    def test_fragment_and_torn_tail(self):
        items = [event(1,b"A"*1729),event(2,b"B"*832)]
        seal = self.save(items)
        self.assertEqual(self.path.stat().st_size,4*1024)
        self.assertEqual(list(x.read(self.path,self.scope,seal)),items)
        data = self.path.read_bytes()
        for bad in [data[:-1024],data[:-1],data[:1024]+data[2048:]+data[1024:2048]]:
            self.path.write_bytes(bad)
            with self.assertRaises(Stop):
                list(x.read(self.path,self.scope,seal))

    def test_wrong_session_skip_or_repeat_chain(self):
        with x.Writer(self.path,self.scope,lambda n,e: True) as w:
            w.add(event(1))
            w.add(event(2,kind=2,ref=1))
            with self.assertRaises(Stop):
                w.add(event(3,kind=2,ref=2))
        self.assertIsNone(w.seal)
        for bad in [event(4),event(3,source=6),event(3,kind=2,ref=3),
                    event(3,bytes(13),kind=2,ref=1),event(3,losses=1)]:
            path = self.path.with_name(uuid4().hex)
            with self.assertRaises(Stop),x.Writer(path,self.scope,lambda n,e: True) as w:
                w.add(event(1))
                w.add(event(2))
                w.add(bad)

    def test_budget_and_missing_proof(self):
        with self.assertRaises(Stop),x.Writer(self.path,self.scope,lambda n,e: True) as w:
            w.add(event(1,bytes(832+11*896+1)))
        self.assertEqual(self.path.stat().st_size,0)
        with self.assertRaises(Stop),x.Writer(self.path.with_name("bad"),self.scope,
                                             lambda n,e: False) as w:
            w.add(event(1))

    def test_unknown_link_and_loss_under_silence(self):
        seal = self.save([event(1,b"",kind=4,transmission=0)])
        self.assertEqual(list(x.read(self.path,self.scope,seal))[0].losses,0)
        with self.assertRaises(Stop):
            x.observations(self.path,self.scope,seal,self.beats(1))
        self.path = self.path.with_name("silent")
        seal = self.save([])
        self.assertEqual(x.observations(self.path,self.scope,seal,self.beats(0)),())
        health = x.Health(500000,(x.Pulse(0,1,0),x.Pulse(500000,2,0,False),x.Pulse(1000000,3,0)))
        with self.assertRaises(Stop):
            x.observations(self.path,self.scope,seal,health)

    def test_max_length_and_fragment_corruption(self):
        self.scope = replace(self.scope,reserve_cells=62)
        e = event(1,bytes(65535))
        seal = self.save([e])
        self.assertEqual(seal.cells,74)
        self.assertEqual(list(x.read(self.path,self.scope,seal)),[e])
        parts = bytearray(self.path.read_bytes())
        parts[1040] ^= 1
        self.path.write_bytes(parts)
        with self.assertRaises(Stop):
            list(x.read(self.path,self.scope,seal))
