"""Synthetic F02 offline cases. No serial transport or credentials."""
from dataclasses import replace
import unittest

import f1_install as f


class Recovery(unittest.TestCase):
    board = b"BOARD1"
    images = (b"S1", b"W", b"service", b"N" * 0x6000, b"test-loader", b"loader")
    pair = None

    @classmethod
    def setUpClass(cls):
        cls.pair = f.identity(cls.board, b"I"*24, b"C"*24, b"M"*16)
        cls.manifest = f.inventory(17, cls.board, cls.images)
        cls.flash = bytearray(b"\xff" * 0x2000000)

    def journal(self, phase, **kw):
        plan = self.pair if phase not in f.PREFIX else None
        return f.Journal(17, self.board, f.digest(self.manifest), phase,
                         None if plan is None else f.digest(plan), **kw)

    def read(self, phase, **kw):
        j = self.journal(phase) if isinstance(phase, str) else phase
        data = dict(board=self.board, manifest=self.manifest, images=self.images,
                    flash=bytes(self.flash), pair=self.pair if j.plan else None,
                    exclusive=True, held=True, running=False)
        return f.recover(j, **(data | kw))

    def setUp(self):
        self.flash[:] = b"\xff" * len(self.flash)

    def stage(self, count=5):
        for offset, blob in list(zip((0x8000, 0x40000, 0x540000, 0x9000, 0), self.images))[:count]:
            self.flash[offset:offset+len(blob)] = blob

    def test_prefix_and_unchanged_areas(self):
        for k in range(5):
            p = f"P0.{k}"
            self.assertEqual(self.read(p), p)
            self.stage(k+1)
            self.assertEqual(self.read(self.journal(p, issued=True)), f.PREFIX[k+1])
            self.assertEqual(self.read(p), "X")
        self.flash[-1] = 0
        self.assertEqual(self.read("S0"), "X")

    def test_ownership_read_and_manifest(self):
        for args in (dict(board=b"BOARD2"), dict(exclusive=False), dict(held=None),
                     dict(flash=b""), dict(manifest=self.manifest+b" "),
                     dict(images=self.images[:-1]+(b"foreign",))):
            self.assertEqual(self.read("P0.0", **args), "X")
        self.assertEqual(self.read("P0.0", running=True), "WAIT")

    def test_plan_and_pair(self):
        self.stage()
        self.assertEqual(self.read("S0"), "S0")
        self.assertEqual(self.read(self.journal("S0", issued=True)), "X")
        self.assertEqual(self.read("Q0"), "Q0")
        self.assertEqual(self.read("Q0", pair=None), "X")
        bad = self.pair[:-1] + b"!"
        self.assertEqual(self.read(replace(self.journal("Q0"), plan=f.digest(bad)), pair=bad), "X")
        self.assertEqual(self.read("Q0", prepared=True), "S1")
        self.assertEqual(self.read("Q0", held=False), "X")

    def page(self, n, data):
        start = (3008+4665+n)*4096
        self.flash[start:start+4096] = data

    def test_interruption_boundaries(self):
        self.stage()
        creating = self.journal("S1", issued=True)
        self.page(102, self.pair[4096:])
        self.assertEqual(self.read(creating), "X")
        self.page(102, b"\xff"*4096)
        self.assertEqual(self.read(self.journal("S2.1", issued=True)), "X")
        self.page(70, self.pair[:4096])
        self.assertEqual(self.read(creating), "Q1")
        self.assertEqual(self.read("Q1", prepared=True), "S2.1")
        self.page(102, self.pair[4096:])
        self.assertEqual(self.read(creating), "Q3")
        self.assertEqual(self.read("Q3", prepared=True), "S2.3")
        self.page(2, f.root(self.pair))
        self.assertEqual(self.read(creating), "S3")
        self.assertEqual(self.read("Q3"), "X")
        self.page(3, bytes(4096))
        self.assertEqual(self.read("S3"), "X")

    def test_selection_retire_loader(self):
        self.stage()
        self.page(70, self.pair[:4096])
        self.page(102, self.pair[4096:])
        self.page(2, f.root(self.pair))
        self.flash[0x10000:0x10020] = f.selection(f.digest(b"W"))
        self.assertEqual(self.read(self.journal("S3", issued=True)), "S4")
        self.flash[0x23000:0x23090] = f.acceptance(f.digest(b"W"))
        self.assertEqual(self.read(self.journal("S4", issued=True)), "P1")
        self.flash[0x540000:0xa40000] = b"\xff"*0x500000
        self.assertEqual(self.read(self.journal("P1", issued=True)), "P2")
        self.flash[:0x8000] = b"loader".ljust(0x8000, b"\xff")
        self.assertEqual(self.read(self.journal("P2", issued=True)), "P3")
        self.assertEqual(self.read("P3", held=False), "X")
        self.flash[0x23080] ^= 1
        self.assertEqual(self.read("P3"), "X")

    def test_release_fence(self):
        j = self.journal("P3", issued=True, attempt=7, challenge=b"c"*32)
        def event(label, boot):
            return (label.ljust(8, b"\0") + (17).to_bytes(8,"little") +
                    (7).to_bytes(8,"little") + b"c"*32 + self.board + bytes(2) +
                    f.digest(b"W") + b"I"*24 + boot.to_bytes(8,"little"))
        entered, ready = event(b"ENTER",0), event(b"READY",1)
        self.assertEqual(self.read(replace(j, enter=entered)), "X")
        j = replace(j, release=event(b"RELEASE",1))
        self.assertEqual(self.read(j, held=False), "W1")
        self.assertEqual(self.read(replace(j, registered=True)), "W2")
        self.assertEqual(self.read(replace(j, ready=ready, registered=True)), "X")
        j = replace(j, enter=entered)
        self.assertEqual(self.read(j), "W2")
        self.assertEqual(self.read(replace(j, ready=ready)), "X")
        self.assertEqual(self.read(replace(j, ready=ready, registered=True)), "W3")
        self.assertEqual(self.read(replace(j, challenge=b"x"*32)), "X")


if __name__ == "__main__":
    unittest.main()
