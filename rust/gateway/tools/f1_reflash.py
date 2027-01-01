"""F1.0 force reflash of the same A0 image, via an already prepared S3 ROM.

ROM loads only the approved esptool RAM stub for 32 MiB addressing.
No CLI, reset, application protocol or automatic retry. This is separate
from F02 installation. On any exception retain the backup and consumed order,
keep the board in download mode and inspect it before a new decision.
The returned digest proves readback only. The operator still verifies startup.
"""
from dataclasses import dataclass
from struct import pack
from typing import Protocol
from zlib import crc32

import f1_install as f
from f1_journal import _require
import f1_readback as r
import f1_transport as transport

# Fixed SDK3 ROM-only loader and S1 table. A new loader requires review.
BOOT = bytes.fromhex("b664d1b2700117482ed54e8065d4425889aec625ed13ab7987945c21c5c65ecc")
TABLE = bytes.fromhex("371e13b0f47ebe5edea690bffc2beb6e9dc344f10c5ae4504fb1a041e377fb79")
WORK_PIN = bytes.fromhex("6495f4a33d492547efc1ef33b5e96d4613f7e7d91e7ef956eeb0371be4235fc1")
BASE = 0x40000


@dataclass(frozen=True)
class Order:
    access: r.Plan  # destination is the existing private full-chip backup
    decision: bytes
    power: bytes
    addressing: bytes  # evidence for the 32 MiB S3 RAM-stub route
    backup: bytes
    before: bytes  # fresh full-chip hash, also after interruption
    work: bytes  # independently approved complete signed W
    length: int
    stub: bytes  # approved SHA-256 of the esptool stub, bound in the order


@dataclass(frozen=True)
class _Write:
    """No selectable erase phase or offset from the request."""
    phase = "F1-reflash"
    address = BASE


class Authority(Protocol):
    """Trusted external owner. No permit is created by the adapter."""
    def consume(self, order: Order, nonce: bytes) -> r.Permit | None:
        """Verify the exact order and original rights, including opening the
        bridge, ROM/JEDEC, both reads and one write. Durably spend decision
        once across processes and restarts before issuing the receipt. Authorization covers the pinned RAM stub."""
        ...

    def reread(self, sequence: int) -> r.Permit:
        """Read the committed receipt independently."""
        ...

    def held(self, order: Order) -> bool:
        """Continuous exclusive custody, power, ROM hold and valid authority."""
        ...


def _signature(image):
    # ESP-IDF secure boot V2 RSA block, espsecure 5.3.1 validate_signature_block
    # and verify_signature_v2. Trust the fixed digest, never the file alone.
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import padding, rsa, utils

    tail = image[-4096:]
    if (image[0] != 0xe9 or image[12:14] != b"\x09\x00" or image[23] != 1
            or image[80:112] != b"af-f1-s1-n32".ljust(32,b"\0")
            or tail[:4] != b"\xe7\x02\0\0" or tail[1200:1216] != bytes(16)
            or tail[1216:] != b"\xff"*(4096-1216)
            or tail[1196:1200] != pack("<I",crc32(tail[:1196]))
            or f.digest(tail[36:812]) != WORK_PIN
            or tail[4:36] != f.digest(image[:-4096])):
        return False
    key = rsa.RSAPublicNumbers(int.from_bytes(tail[420:424],"little"),
                               int.from_bytes(tail[36:420],"little")).public_key()
    try:
        key.verify(tail[812:1196][::-1],tail[4:36],
                   padding.PSS(mgf=padding.MGF1(hashes.SHA256()),salt_length=32),
                   utils.Prehashed(hashes.SHA256()))
    except InvalidSignature:
        return False
    return True


def _backup(order):
    path = order.access.destination
    _require(isinstance(path,r.Path) and path.is_absolute() and path.is_file()
             and not path.is_symlink() and path.resolve() == path
             and not str(path).startswith(("//","\\\\")) and ":" not in path.name)
    with path.open("rb") as stream:
        return stream.read(f.SIZE + 1)


def _metadata(data, w):
    _require(type(data) is bytes and len(data) == f.SIZE
             and data[:f.SIZE//2] != data[f.SIZE//2:]
             and f.digest(data[:26048]) == BOOT
             and data[26048:0x8000] == b"\xff"*(0x8000-26048)
             and f.digest(data[0x8000:0x8c00]) == TABLE
             and data[0x8c00:0x9000] == b"\xff"*1024
             and data[0x10000:0x12000] == f.selection(w).ljust(8192,b"\xff")
             and data[0x23000:0x26000] == f.acceptance(w).ljust(12288,b"\xff"))


def reflash(order: Order, image: bytes, owner: Authority) -> bytes:
    """Caller supplies immutable approved signed W and the protected owner.
    Reject every state except F02's exact accepted A0 and VALID selector.
    The backup can include an interrupted W. Only W may differ from it.
    """
    _require(type(order) is Order and type(image) is bytes
             and type(order.length) is int and order.length == len(image)
             and 0x11000 <= len(image) <= 0x4f1000 and len(image)%65536 == f.PAGE)
    plan = order.access
    port = transport._validate(plan,None,None)
    for value in (order.decision,order.power,order.addressing,order.backup,order.before,order.work):
        _require(f._identifier(value,32))
    vid, pid = int(plan.usb.instance[8:12],16), int(plan.usb.instance[17:21],16)
    _require(vid != 0x303a and type(order.stub) is bytes and order.stub == transport.STUB_SHA256
             and f.digest(image) == order.work and _signature(image) is True)
    _require(transport._EXCLUSIVE.acquire(blocking=False))
    try:
        r._consume(owner,order)
        saved = _backup(order)
        _metadata(saved,order.work)
        _require(f.digest(saved) == order.backup)
        end = BASE + len(image)
        expected = saved[:BASE] + image + saved[end:]
        _require(owner.held(order) is True and r._usb_matches(plan.usb,port) is True)
        with r._rom(port,plan.usb) as (rom,sizes):
            stream = rom._port

            def live():
                _require(owner.held(order) is True and stream.is_open is True
                         and stream.exclusive is True and stream.port == port
                         and r._usb_matches(plan.usb,port) is True)

            def guard(loader):
                live()
                _require(loader._port is stream)
                transport._guard(loader,sizes,plan,port,lambda _: owner.held(order))

            live()
            _require(rom.IS_STUB is False and sizes.get(plan.jedec >> 16) == "32MB")
            rom.cache.update(usb_vid=vid,usb_pid=pid)
            rom.sync()
            _require(rom.sync_stub_detected is False)
            payload = transport._pinned(rom)
            guard(rom)
            stub = rom.run_stub(payload)
            _require(stub.IS_STUB is True and stub.FLASH_SECTOR_SIZE == f.PAGE)
            guard(stub)
            stub.flash_set_parameters(f.SIZE)
            before = transport._snapshot(stub)
            _metadata(before,order.work)
            _require(f.digest(before) == order.before and before[:BASE] == saved[:BASE]
                     and before[end:] == saved[end:])
            _require(stub.get_erase_size(BASE,len(image)) == len(image))
            guard(stub)
            # One sector-aligned FLASH_BEGIN, one command per page and a
            # stub-only completion barrier with reboot explicitly disabled.
            transport._dispatch(stub,_Write(),image,live)
            guard(stub)
            after = transport._snapshot(stub)
            _require(after == expected)
            guard(stub)
        return f.digest(after)
    finally:
        transport._EXCLUSIVE.release()
