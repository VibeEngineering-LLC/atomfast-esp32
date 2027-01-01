"""Synthetic authorizations only. Retain cases in F1_TEST_ROOT."""
from dataclasses import replace
import os
from pathlib import Path
from secrets import token_bytes
from struct import pack
import unittest
from unittest.mock import patch
from uuid import uuid4

import f1_authority as a
import f1_install as f
import f1_reflash as rf
import f1_modes as m
import f1_readback as r
import f1_stage as st
import f1_transport as transport
from f1_journal import Stop


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"),"set F1_TEST_ROOT for retained examples")
class Permissions(unittest.TestCase):
    def setUp(self):
        root = Path(os.environ["F1_TEST_ROOT"]) / uuid4().hex
        self.data,self.anchor = root/"pc"/"data",root/"trusted"/"anchor"
        self.data.parent.mkdir(parents=True)
        self.anchor.parent.mkdir()
        self.session = b"U"*32
        self.target = st.Target(b"BOARD1",b"COM91",bytes(5),f.SIZE,self.session)
        self.kit = st.Kit(self.target,7,b"M"*32,f.BLANK_HASH,b"A"*32,b"R"*32,b"S"*32)
        self.usb = r.Usb(r"USB\VID_10C4&PID_EA60\TEST",r"\Device\Fake")
        self.ident = r.Identify(b"COM91",self.usb,b"A"*32,b"P"*32,self.session)
        self.plan = r.Plan(self.target,self.usb,0x1940ef,root/"copy",b"A"*32,b"P"*32,b"J"*32)
        self.head = b"H"*32
        self.cmd = st.Request(self.kit,1,b"C"*32,self.head,"P0.0","P0.1",0,32,
                              b"S"*32,b"R"*32,b"F"*32,b"B"*256)
        self.owned = True
        self.args = self.data,self.anchor,self.session,lambda target: self.owned
        self.authorize = self.grant

    def grant(self,request,n,head,nonce):
        task,key = token_bytes(32),a.fingerprint(request)
        return (a.Order(task,self.session,n,head,key),
                a.Approval(task,n,head,key,nonce,token_bytes(32)))

    def open(self,create=False):
        return a.Authority(*self.args,self.authorize,create=create)

    def reflash_request(self):
        return rf.Order(self.plan,b"D"*32,b"P"*32,b"R"*32,b"B"*32,
                        b"T"*32,b"W"*32,0x11000,transport.STUB_SHA256)

    def test_reflash_requires_separate_decision_and_current_ownership(self):
        req = self.reflash_request()
        with self.open(True) as o:
            r._consume(o,self.plan)
            with self.assertRaises(Stop):
                r._consume(o,req)
        def authorize(*args):
            self.assertEqual(args[0],req)
            return self.grant(*args)
        opts = dict(authorize_reflash=authorize,hold_reflash=lambda order: order == req)
        with a.Authority(*self.args,self.grant,**opts) as o:
            self.assertFalse(o.held(req))
            r._consume(o,req)
            self.assertTrue(o.held(req))
            self.assertFalse(o.held(replace(req,before=b"X"*32)))
        with a.Authority(*self.args,self.grant,**opts) as o:
            self.assertEqual(o.reread(2).plan,req)
            self.assertFalse(o.held(req))
            with self.assertRaises(Stop):
                r._consume(o,replace(req,before=b"X"*32))
        with a.Authority(*self.args,self.grant,authorize_reflash=self.grant,
                         hold_reflash=lambda _:True) as o:
            new = replace(req,decision=b"N"*32)
            r._consume(o,new)
            self.owned = False
            self.assertFalse(o.held(new))
            self.owned = True
            self.assertFalse(o.held(new))

    def test_reflash_permission_cannot_authorize_another_request(self):
        req = self.reflash_request()
        wrong = lambda *_: None
        with a.Authority(*self.args,wrong,create=True,authorize_reflash=self.grant,
                         hold_reflash=lambda _:True) as o:
            with self.assertRaises(Stop):
                r._consume(o,transport.Access(self.plan,None))
        def substitute(request,*args):
            return self.grant(request.access,*args)
        with a.Authority(*self.args,self.grant,authorize_reflash=substitute,
                         hold_reflash=lambda _:True) as o,self.assertRaises(Stop):
            r._consume(o,req)

    def test_all_protocols_restart(self):
        packets = [self.ident,r.Probe(self.ident,b"BOARD1",0,0),self.plan,
                   transport.Access(self.plan,None),transport.Access(self.plan,self.kit),
                   m.Plan(self.kit,self.usb,b"W"*32,self.head),
                   m.Plan(self.kit,self.usb,b"W"*32,self.head,
                          pack("<8sQQ32s6s2x32s24sQ",b"RELEASE",7,1,b"C"*32,b"BOARD1",
                               b"W"*32,b"I"*24,1))]
        changes = ((32,64,b"1"*32,b"2"*32),)
        service = st.ServiceRequest(self.kit,"S1",self.head,b"F"*32,b"D"*256,changes,b"E"*32)
        with self.open(True) as o:
            for p in packets:
                r._consume(o,p)
            st._approve(o,self.cmd)
            st._approve(o,service)
        with self.open() as o:
            for i,p in enumerate(packets,1):
                self.assertEqual(o.reread(i).plan,p)
            self.assertEqual(o.reread(8),st.Receipt(self.cmd,8))
            self.assertEqual(o.reread(9),st.Receipt(service,9))
            with self.assertRaises(Stop):
                st._approve(o,self.cmd)
        with self.open() as o:
            with self.assertRaises(Stop):
                r._consume(o,packets[-1])

    def test_denied_or_forged_confirmation(self):
        for result in (None,True,(None,None)):
            self.authorize = lambda *args: result
            with self.open(not self.data.exists()) as o,self.assertRaises(Stop):
                o.consume(self.cmd)
        def bad(*args):
            order,approval = self.grant(*args)
            return order,replace(approval,nonce=b"?"*32)
        self.authorize = bad
        with self.open() as o,self.assertRaises(Stop):
            o.consume(self.cmd)
        self.authorize = self.grant
        with self.open() as o:
            self.assertEqual(o.consume(self.cmd).sequence,1)

    def test_lost_lease_and_wrong_target(self):
        with self.open(True) as o:
            self.assertTrue(o.custody(self.target))
            self.owned = False
            self.assertFalse(o.custody(self.target))
            self.owned = True
            with self.assertRaises(Stop):
                o.consume(self.cmd)
        with self.open() as o:
            r._consume(o,self.plan)
            self.assertFalse(o.custody(replace(self.target,board=b"OTHER1")))

    def test_nonce_and_order_replay(self):
        nonce = token_bytes(32)
        with self.open(True) as o:
            o.consume(self.plan,nonce)
            with self.assertRaises(Stop):
                o.consume(self.plan,nonce)
        def reused(*args):
            order,approval = self.grant(*args)
            return replace(order,task_id=self.head),replace(approval,task_id=self.head)
        self.authorize = reused
        with self.open() as o:
            r._consume(o,self.plan)
            with self.assertRaises(Stop):
                r._consume(o,self.plan)

    def test_power_loss_before_anchor(self):
        with self.open(True) as o:
            original = a._append
            def interrupted(file,blob):
                if Path(file.name) == self.anchor:
                    raise OSError("interrupted")
                original(file,blob)
            with patch.object(a,"_append",interrupted),self.assertRaises(OSError):
                o.consume(self.cmd)
            with self.assertRaises(Stop):
                o.reread(1)
        with self.assertRaises(Stop),self.open():
            pass

    def test_rollback_tamper_and_lock(self):
        with self.open(True) as o:
            pass
        header = self.data.read_bytes()
        with self.open() as o:
            o.consume(self.cmd)
            with self.assertRaises((OSError,Stop)),self.open():
                pass
        record = self.data.read_bytes()
        for bad in (header,record[:-1],record+b"x",record[:-1]+b"!"):
            self.data.write_bytes(bad)
            with self.assertRaises(Stop),self.open():
                pass

    def test_separate_decision_files(self):
        roots = [self.data.parent.parent/name for name in ("out","orders","approvals")]
        for folder in roots:
            folder.mkdir()
        def notify(path):
            import json
            challenge = json.loads(path.read_bytes())
            self.assertEqual(challenge["request_sha256"],a.fingerprint(self.cmd).hex())
            self.assertEqual(challenge["session_id"],self.session.hex())
            self.assertEqual(challenge["sequence"],1)
            order = a.Order(self.head,self.session,1,bytes.fromhex(challenge["head"]),
                            a.fingerprint(self.cmd))
            confirmation = a.Approval(self.head,1,order.head,order.request,
                                      bytes.fromhex(challenge["nonce"]),b"Y"*32)
            for folder,decision in zip(roots[1:],(order,confirmation)):
                (folder/path.name).write_bytes(a.decision_bytes(decision))
        self.authorize = a.FileDecisions(*roots,self.session,notify)
        with self.open(True) as o:
            st._approve(o,self.cmd)
        with self.open() as o:
            self.assertEqual(o.reread(1),st.Receipt(self.cmd,1))
        with self.assertRaises(Stop):
            a.FileDecisions(roots[0],roots[1],roots[1],self.session,notify)

    def test_no_files_no_permission(self):
        roots = [self.data.parent.parent/name for name in ("out","orders","approvals")]
        for folder in roots:
            folder.mkdir()
        self.authorize = a.FileDecisions(*roots,self.session,lambda path: True)
        with self.open(True) as o,self.assertRaises(FileNotFoundError):
            o.consume(self.cmd)
        with self.open() as o,self.assertRaises(Stop):
            o.reread(1)

    def test_live_target_pin_survives_refresh(self):
        with self.open(True) as o:
            self.assertTrue(o.custody(self.target))
            r._consume(o,self.ident)
            with self.assertRaises(Stop):
                r._consume(o,r.Probe(self.ident,b"OTHER1",0,0))

    def test_replay_stops_before_requesting_another_decision(self):
        with self.open(True) as o:
            st._approve(o,self.cmd)
        self.authorize = lambda *args: self.fail("duplicate should not request a permit")
        with self.open() as o,self.assertRaises(Stop):
            st._approve(o,self.cmd)
