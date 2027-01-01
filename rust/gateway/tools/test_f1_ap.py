import hashlib
import unittest
from struct import pack_into

import f1_ap as a
from f1_install import _crc
from f1_journal import Stop


class TestAP(unittest.TestCase):
    def setUp(self):
        buf = bytearray(2**21)
        buf[:8] = b"F1AP\1\0\0\0"
        pack_into("<15Q", buf, 8, 7, 100, 150, 3640000150, 3642000150,
                  3, 3, 0, 0, 0, 0, 0, 0, 2, 1)
        buf[128:152] = b"x"*24
        self.buf = bytes(buf)
        self.digest = hashlib.sha256(self.buf).digest()

    def page(self, boot, after):
        self.assertEqual(boot, 7 if after else 0)
        count = min(63, 4096-after)
        page = bytearray(128)
        page[:8] = self.buf[:8]
        pack_into("<5Q", page, 8, 7, after, count, 4096, 0)
        page[48:80] = self.digest
        page += self.buf[after*512:(after+count)*512]
        page[80:84] = _crc(page)
        return bytes(page)

    def test_collect_and_no_credit_for_empty(self):
        self.assertEqual(a.collect(self.page, 7), self.buf)
        with self.assertRaises(Stop):
            a.verify(self.buf, 7, b"x"*24, 3, (), (), None)

    def test_interrupted(self):
        for field in (8,16,24,32,40,48,80,84,128):
            def fault(boot, after):
                page = bytearray(self.page(boot, after))
                if after == 63:
                    page[field] ^= 1
                    if field not in (80, 128):
                        page[80:84] = bytes(4)
                        page[80:84] = _crc(page)
                return bytes(page)
            with self.subTest(field=field), self.assertRaises(Stop):
                a.collect(fault, 7)

    def test_input_comparison(self):
        row = bytearray(384)
        pack_into("<6Q", row, 0, 1, 102, 4, 3, 2, 1)
        row[80:112] = a.UUIDS
        pack_into("<HHBBBB", row, 112, 1, 14, 1, 0, 8, 4)
        row[120:134] = bytes(range(14))
        pack_into("<Q", row, 160, 104)
        row[188:192] = _crc(row)
        a.check_input(bytes(row), 1, bytes(range(14)))
        for field in (0,119,121,133,134):
            bad = bytearray(row)
            bad[field] ^= 1
            bad[188:192] = bytes(4)
            bad[188:192] = _crc(bad)
            with self.assertRaises(Stop):
                a.check_input(bytes(bad), 1, bytes(range(14)))


