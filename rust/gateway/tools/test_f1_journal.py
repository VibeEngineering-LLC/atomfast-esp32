"""Run with F1_TEST_ROOT set to an approved scratch directory. Retain all cases."""
import os
from pathlib import Path
import unittest
from unittest.mock import patch
from uuid import uuid4

import f1_install as f
import f1_journal as log


@unittest.skipUnless(os.environ.get("F1_TEST_ROOT"), "set F1_TEST_ROOT to retain durable evidence")
class Durable(unittest.TestCase):
    images = (b"S1", b"work", b"service", b"N"*0x6000, b"test", b"working")
    board = b"BOARD1"
    blank = b"\xff" * f.SIZE
    manifest = f.inventory(9, board, images)

    def setUp(self):
        self.root = Path(os.environ["F1_TEST_ROOT"]) / uuid4().hex
        self.root.mkdir(parents=True)
        self.data = self.root / "evidence.bin"
        self.anchor = self.root / "trusted" / "anchor.bin"
        self.anchor.parent.mkdir()
        self.args = self.data, self.anchor, self.manifest, self.images
        self.observation = dict(board=self.board, flash=self.blank, held=True,
                                exclusive=True, running=False)
        self.open = lambda: log.Store(*self.args)

    def test_restart_requires_observation_and_fresh_challenge(self):
        with log.Store(*self.args, create=True) as s:
            s.reserve(self.observation, b"a"*32)
            frame = s.issue(self.observation)
            self.assertEqual(frame[:16], b"stage-v1".ljust(16,b"\0"))
            self.assertEqual(frame[24:32], (1).to_bytes(8,"little"))
            with self.assertRaises(log.Stop):
                s.issue(self.observation)
        with self.open() as s:
            self.assertTrue(s.checkpoint.issued)
            with self.assertRaises(log.Stop):
                s.reserve(self.observation, b"b"*32)
            with self.assertRaises(log.Stop):
                s.issue(self.observation)
            with self.assertRaises(log.Stop):
                s.settle(self.observation | {"running": True})
            self.assertEqual(s.settle(self.observation), "P0.0")
            with self.assertRaises(log.Stop):
                s.reserve(self.observation, b"a"*32)
            s.reserve(self.observation, b"b"*32)
            self.assertEqual(s.checkpoint.attempt, 2)

    def test_stage_and_plan(self):
        flash = bytearray(self.blank)
        with log.Store(*self.args, create=True) as s:
            for k, blob in enumerate(self.images[:5]):
                s.reserve(self.observation, bytes([k+1])*32)
                self.assertEqual(s.issue(self.observation)[71], k)
                offset = f.LAYOUT[k][0]
                flash[offset:offset+len(blob)] = blob
                self.observation["flash"] = bytes(flash)
                self.assertEqual(s.settle(self.observation), f.PREFIX[k+1])
            s.reserve(self.observation, b"p"*32)
            bind = s.issue(self.observation)
            self.assertEqual(bind[:7], b"bind-v1")
            s.confirm(self.observation, bind[:200]+bytes([0,5])+bytes(54))
            plan = s.issue(self.observation)
            self.assertEqual(plan[:7], b"plan-v1")
            pages = f.identity(self.board, b"I"*24, b"C"*24, b"M"*16)
            reply = (plan[:104] + f.digest(pages[:4096]) + f.digest(pages[4096:]) +
                     plan[168:200]+bytes([0,5])+bytes(54)+pages)
            # Copy the exact cut after issue and before the plan was saved.
            cut = self.root / "interrupted.bin"
            control = self.root / "trusted" / "interrupted.bin"
            cut.write_bytes(self.data.read_bytes())
            s._anchor.seek(0)
            control.write_bytes(s._anchor.read())
            with log.Store(cut, control, self.manifest, self.images) as interrupted:
                for late in (b"", reply[:-1], reply):
                    with self.assertRaises(log.Stop):
                        interrupted.settle(self.observation, reply=late)
            with self.assertRaises(log.Stop):
                s.save_plan(reply[:-1])
            s.save_plan(reply)
            self.assertEqual(s.pair,pages)
            self.assertEqual(s.checkpoint.phase,"S0")
            with self.assertRaises(log.Stop):
                s.save_plan(reply)
        with self.open() as s:
            with self.assertRaises(log.Stop):
                s.reserve(self.observation,b"x"*32)
            self.assertEqual(s.settle(self.observation),"Q0")
        with self.open() as s:
            self.assertEqual(s.pair, pages)
            s.reserve(self.observation, b"q"*32)
            bind = s.issue(self.observation)
            s.confirm(self.observation, bind[:200]+bytes([0,5])+bytes(54))
            transfer = s.issue(self.observation)
            self.assertEqual(transfer[256:], pages)
            s.confirm(self.observation, transfer[:200]+bytes([0,5])+bytes(54))
            self.assertEqual(s.issue(self.observation)[:9], b"create-v1")
        with self.open() as s:
            flash[f.PROTECTED+70*4096:f.PROTECTED+71*4096] = pages[:4096]
            self.assertEqual(s.settle(self.observation | {"flash": bytes(flash)}), "Q1")

    def test_tamper_and_rollback(self):
        with log.Store(*self.args, create=True) as s:
            original = self.data.read_bytes()
            s.reserve(self.observation, b"a"*32)
        current = self.data.read_bytes()
        for broken in (current[:-1], current+b"x", bytes(len(current)), original):
            self.data.write_bytes(broken)
            with self.assertRaises(log.Stop), self.open():
                self.fail("untrusted journal")
        self.data.write_bytes(current)
        self.anchor.write_bytes(self.anchor.read_bytes()[:-1])
        with self.assertRaises(log.Stop), self.open():
            self.fail("short anchor")

    def test_crash_after_log_before_anchor(self):
        with log.Store(*self.args, create=True) as s:
            with patch.object(log.os, "fsync", side_effect=OSError("fault")):
                with self.assertRaises(OSError):
                    s.reserve(self.observation, b"a"*32)
            with self.assertRaises(log.Stop):
                s.issue(self.observation)
        with self.assertRaises(log.Stop), self.open():
            self.fail("unanchored tail")

    def test_exclusive_and_manifest(self):
        with log.Store(*self.args, create=True):
            with self.assertRaises((OSError, log.Stop)), self.open():
                self.fail("second writer")
        with self.assertRaises((OSError, log.Stop)), log.Store(*self.args, create=True):
            self.fail("recreated")
        with self.assertRaises(log.Stop), log.Store(self.data, self.anchor,
                                                   f.inventory(10,self.board,self.images), self.images):
            self.fail("wrong installation")
