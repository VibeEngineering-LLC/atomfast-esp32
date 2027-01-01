"""No real serial port, bootloader, key material or on-disk backup."""
from contextlib import contextmanager
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from struct import unpack_from
from unittest import TestCase, main
from unittest.mock import patch

import f1_install as f
import f1_journal as j
import f1_readback as r
import f1_reflash as tool
from f1_stage import Target


PINNED = object()


class Rom:
    IS_STUB = False
    FLASH_SECTOR_SIZE = 4096
    FLASH_WRITE_SIZE = 16384
    ESP_CMDS = {"FLASH_DATA": 3}
    CHIP_NAME = "ESP32-S3"
    sync_stub_detected = secure_download_mode = stub_is_disabled = False

    def __init__(self, flash):
        self.flash = bytearray(flash)
        self._port = SimpleNamespace(port="COM91", is_open=True, exclusive=True, baudrate=115200)
        self.starts = []
        self.blocks = []
        self.fault = ""
        self.cache = {}
        self.finishes = []
        self.attached = 0

    def sync(self):
        pass

    def get_security_info(self, cache):
        return dict(chip_id=9, flags=0, flash_crypt_cnt=0)

    def read_mac(self):
        return b"OTHER1" if self.fault == "board" else b"BOARD1"

    def flash_id(self, cache):
        return 0x1940ef

    def get_secure_boot_enabled(self):
        return 0

    def get_flash_encryption_enabled(self):
        return False

    def flash_type(self):
        return 1

    def run_stub(self, payload):
        assert payload is PINNED
        self.attached += 1
        self.IS_STUB = True
        return self

    def flash_set_parameters(self, size):
        assert self.IS_STUB and size == f.SIZE

    def flash_finish(self, reboot):
        assert self.IS_STUB and not reboot
        self.finishes.append(reboot)
        if self.fault == "barrier":
            raise TimeoutError

    def read_flash(self, at, n):
        assert self.IS_STUB
        if self.fault == "wrap":
            at %= f.SIZE//2
        return bytes(self.flash[at:at+n])

    def get_erase_size(self, at, n):
        return n + (self.fault == "span")

    def flash_begin(self, n, at, encrypted_write, logging):
        assert not encrypted_write and not logging
        self.starts.append((at,n))
        self.flash[at:at+n] = b"\xff"*n
        if self.fault == "erase":
            raise TimeoutError
        return n//4096

    def checksum(self, block):
        return 17

    def check_command(self, label, op, request, check):
        n, seq, a, b = unpack_from("<IIII", request)
        assert (op, check, n, a, b) == (3, 17, 4096, 0, 0)
        assert len(request) == 16+n
        self.blocks.append(seq)
        at = 0x40000 + seq*n
        self.flash[at:at+n] = request[16:]
        if self.fault == "lost":
            raise TimeoutError
        if seq == 0 and self.fault == "adjacent":
            self.flash[at-1] ^= 1
        if seq == 0 and self.fault == "upper":
            self.flash[0x1000001] ^= 1
        if seq == 0 and self.fault == "changed":
            self.flash[at] ^= 1


class Owner:
    def __init__(self):
        self.log = {}

    def consume(self, order, nonce):
        if order.decision in self.log:
            return None
        receipt = r.Permit(order, nonce, len(self.log)+1)
        self.log[order.decision] = receipt
        return receipt

    def reread(self, sequence):
        return list(self.log.values())[sequence-1]

    def held(self, order):
        return True


class Restore(TestCase):
    def setUp(self):
        self.image = b"W"*0x11000
        w = f.digest(self.image)
        snapshot = bytearray(b"\xff"*f.SIZE)
        snapshot[:26048] = b"L"*26048
        snapshot[0x8000:0x8c00] = b"S"*3072
        snapshot[0x10000:0x10020] = f.selection(w)
        snapshot[0x23000:0x23090] = f.acceptance(w)
        snapshot[0x40000:0x51000] = self.image
        snapshot[0x51000] = 0x77
        snapshot[-1] = 0x23
        self.backup = bytes(snapshot)
        self.rom = Rom(snapshot)
        self.rom.flash[0x40000] ^= 1
        self.owner = Owner()
        target = Target(b"BOARD1",b"COM91",bytes(5),f.SIZE,b"c"*32)
        usb = r.Usb(r"USB\VID_10C4&PID_EA60\SYNTH",r"\Device\Fake91")
        access = r.Plan(target, usb, 0x1940ef, Path.cwd()/"fake-only", b"a"*32,b"p"*32,b"j"*32)
        self.order = tool.Order(access, b"D"*32, b"P"*32, b"R"*32, f.digest(self.backup),
                                f.digest(self.rom.flash), w, len(self.image),tool.transport.STUB_SHA256)

        @contextmanager
        def opened(port, usb):
            self.assertEqual(port, "COM91")
            self.rom.IS_STUB = False
            yield self.rom, {0x19:"32MB"}

        for p in (patch.object(tool.transport, "_pinned", return_value=PINNED),
                  patch.object(r, "_rom", opened), patch.object(r, "_usb_matches",return_value=True),
                  patch.object(tool, "_backup",side_effect=lambda order:self.backup),
                  patch.object(tool, "BOOT",f.digest(b"L"*26048)),
                  patch.object(tool, "TABLE",f.digest(b"S"*3072)),
                  patch.object(tool, "_signature",return_value=True)):
            p.start()
            self.addCleanup(p.stop)

    def run_once(self):
        return tool.reflash(self.order,self.image,self.owner)

    def test_same_image_only(self):
        result = self.run_once()
        self.assertEqual(result,f.digest(self.backup))
        self.assertTrue(self.rom.flash == self.backup)
        self.assertEqual(self.rom.starts,[(0x40000,0x11000)])
        self.assertEqual(self.rom.blocks,list(range(17)))
        self.assertEqual(self.rom.finishes,[False])
        with self.assertRaises(j.Stop):
            self.run_once()

    def test_interruption_requires_new_decision_and_new_snapshot(self):
        for fault in ("erase","lost"):
            self.rom.fault = fault
            self.order = replace(self.order,decision=f.digest(fault.encode()),before=f.digest(self.rom.flash))
            with self.assertRaises(TimeoutError):
                self.run_once()
            with self.assertRaises(j.Stop):
                self.run_once()
            self.assertTrue(self.rom.flash[:0x40000] == self.backup[:0x40000])
            self.assertTrue(self.rom.flash[0x51000:] == self.backup[0x51000:])
        self.assertEqual(self.rom.blocks,[0])
        self.rom.fault = ""
        self.order = replace(self.order,decision=b"E"*32,before=f.digest(self.rom.flash))
        self.assertEqual(self.run_once(),f.digest(self.backup))

    def test_verify_entire_flash(self):
        for fault in ("changed","adjacent","upper"):
            self.rom.flash[:] = self.backup
            self.rom.flash[0x40000] ^= 1
            self.rom.fault = fault
            self.order = replace(self.order,decision=f.digest(fault.encode()))
            with self.assertRaises(j.Stop):
                self.run_once()
        self.assertEqual(len(self.rom.starts),3)

    def test_metadata_or_history_mismatch(self):
        for at in (0,26048,0x8000,0x10000,0x11000,0x23000,0x25000,0x540000,0xbc0000,0x1000001,f.SIZE-1):
            self.rom.flash[at] ^= 1
            self.order = replace(self.order,decision=f.digest(str(at).encode()),before=f.digest(self.rom.flash))
            with self.assertRaises(j.Stop):
                self.run_once()
            self.rom.flash[at] ^= 1
        self.assertFalse(self.rom.starts)

    def test_matching_bad_backup_and_live_metadata_still_stop(self):
        for at in (0,26048,0x8000,0x8c00,0x10000,0x11000,0x23000,0x25000):
            self.rom.flash[at] ^= 1
            self.backup = bytes(self.rom.flash)
            digest = f.digest(self.backup)
            self.order = replace(self.order,decision=f.digest(str(at).encode()),
                                 before=digest,backup=digest)
            with self.assertRaises(j.Stop):
                self.run_once()
            self.rom.flash[at] ^= 1
        self.assertFalse(self.rom.starts)

    def test_old_snapshot_receipt_or_dropped_power_stops(self):
        with self.assertRaises(j.Stop):
            tool.reflash(replace(self.order,before=b"B"*32),self.image,self.owner)
        self.order = replace(self.order,decision=b"E"*32)
        with patch.object(self.owner,"reread",return_value=None),self.assertRaises(j.Stop):
            self.run_once()
        self.assertFalse(self.rom.starts)
        self.order = replace(self.order,decision=b"F"*32)
        self.owner.held = lambda order: not self.rom.blocks
        with self.assertRaises(j.Stop):
            self.run_once()
        self.assertEqual(self.rom.blocks,[0])
        self.assertEqual(len(self.rom.starts),1)

    def test_stub_pin_and_barrier(self):
        with self.assertRaises(j.Stop):
            tool.reflash(replace(self.order,stub=b"S"*32),self.image,self.owner)
        with patch.object(tool.transport,"_pinned",side_effect=j.Stop),self.assertRaises(j.Stop):
            self.run_once()
        self.assertFalse(self.rom.starts)
        self.assertEqual(self.rom.attached,0)
        self.order = replace(self.order,decision=b"Q"*32)
        self.rom.fault = "barrier"
        with self.assertRaises(TimeoutError):
            self.run_once()
        self.assertEqual(len(self.rom.starts),1)
        self.assertEqual(self.rom.finishes,[False])

    def test_wrong_target_ambiguous_address_or_lost_authority(self):
        for fault in ("board","span","wrap"):
            self.rom.fault = fault
            self.order = replace(self.order,decision=f.digest(fault.encode()))
            with self.assertRaises(j.Stop):
                self.run_once()
        self.rom.fault = ""
        self.owner.held = lambda order:False
        self.order = replace(self.order,decision=b"X"*32)
        with self.assertRaises(j.Stop):
            self.run_once()
        self.assertFalse(self.rom.starts)

    def test_no_unverified_or_different_file(self):
        with patch.object(tool, "_signature",return_value=False),self.assertRaises(j.Stop):
            self.run_once()
        self.image = b"Z"*len(self.image)
        with self.assertRaises(j.Stop):
            self.run_once()
        self.assertFalse(self.rom.starts)


if __name__ == "__main__":
    main()
