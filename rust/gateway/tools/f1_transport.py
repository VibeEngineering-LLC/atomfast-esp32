"""F02 wired transport for a prepared S3 on an external USB/UART bridge.

Only f1_readback opens and identifies a device. The protected owner must bind
Access (including execution of the pinned RAM stub) to the existing permission.
The live custody callback attests the same physical hold, exclusive ownership,
stopped service and installation mode. A port is not evidence of these facts.
Use stage.execute with its separate durable authority for every write.

Only a separately authorized RAM stub may use 921600. ROM stays at 115200.
No reset, automatic reconnect, native USB, ROM fallback or
service handoff. Exit closes the port and leaves the stub running. An interrupted
session needs independent reconciliation, not a retry. JEDEC probing changes
SPI registers; esptool restores only some of them. A blank chip cannot prove
address decoding by repeated reads. The full-size path relies on the specific
S3 + official stub support in esptool 5.3.1 cmds.py:1851-1861.
"""
from base64 import b64decode
from contextlib import contextmanager
from dataclasses import dataclass
from importlib.metadata import version
import json
from pathlib import Path
from struct import pack
from threading import Lock, get_ident

import f1_install as f
import f1_journal as j
from f1_journal import _require
import f1_readback as r
import f1_stage as st


STUB_SHA256 = bytes.fromhex("eefc2fc988afdc6ee77e93650f0ee5d6374cbb349b3daf205ce5e5e2c009e863")
_EXCLUSIVE = Lock()


@dataclass(frozen=True)
class Access:
    plan: r.Plan
    kit: st.Kit | None
    stub_sha256: bytes = STUB_SHA256
    stub_baud: int = 115200


def _baud(value):
    _require(type(value) is int and value in (115200,921600))
    return value


def _pinned(rom):
    """Check both the packaged S3 JSON and the actual segments to be uploaded."""
    _require(version("esptool") == "5.3.1")
    from esptool.loader import StubFlasher
    from esptool.targets.esp32s3 import ESP32S3ROM

    _require(type(rom) is ESP32S3ROM)
    raw = (Path(StubFlasher.STUB_DIR)/"2"/"esp32s3.json").read_bytes()
    _require(f.digest(raw) == STUB_SHA256)
    image = json.loads(raw)
    stub = StubFlasher(rom)
    _require(not stub.plugin_segments and stub.entry == image["entry"])
    for name in ("text", "data"):
        _require(getattr(stub,name) == b64decode(image[name],validate=True)
                 and getattr(stub,name+"_start") == image[name+"_start"])
    return stub


def _validate(plan, kit, store):
    _require(type(plan) is r.Plan and type(plan.target) is st.Target)
    t = plan.target
    port = r._port(t.port,plan.usb)
    _require(f._identifier(t.board,6) and type(t.capacity) is int and t.capacity == f.SIZE
             and type(t.protection) is bytes and len(t.protection) == 5
             and type(plan.jedec) is int and 0 < plan.jedec < 0xffffff
             and plan.jedec & 255 not in (0,0x1f,0x20,255))
    for value in (t.custody,plan.approval,plan.preparation,plan.jedec_approval):
        _require(f._identifier(value,32))
    if kit is None:
        _require(store is None)
    else:
        _require(type(kit) is st.Kit and kit.target == t and kit.original == f.BLANK_HASH
                 and store is not None and kit.manifest == f.digest(f.inventory(
                     kit.number,t.board,store.images)))
        for value in (kit.signatures,kit.recovery,kit.approval):
            _require(f._identifier(value,32))
    return port


def _guard(loader, sizes, plan, port, custody, baud=115200):
    _require(_baud(baud)==115200 or loader.IS_STUB is True)
    stream = loader._port
    _require(custody(plan.target) is True and stream.is_open is True
             and stream.port == port and stream.exclusive is True and stream.baudrate == baud
             and loader.CHIP_NAME == "ESP32-S3" and loader.secure_download_mode is False
             and (loader.IS_STUB is True or loader.stub_is_disabled is False))
    r._identify(loader,sizes,plan,port)
    _require(loader.get_secure_boot_enabled() == 0
             and loader.get_flash_encryption_enabled() is False
             and loader.flash_type() == 1 and custody(plan.target) is True)


def _snapshot(stub):
    # loader.py:1596-1636 packs offset and length as little-endian uint32
    # and checks each complete transfer against the stub's digest.
    _require(stub.IS_STUB is True and stub.FLASH_SECTOR_SIZE == f.PAGE)
    data = bytearray()
    for address in range(0,f.SIZE,1<<16):
        block = stub.read_flash(address,1<<16)
        _require(type(block) is bytes and len(block) == 1<<16)
        data.extend(block)
    _require(len(data) == f.SIZE)
    half = f.SIZE//2
    _require(data[:half] != data[half:] or f.digest(data) == f.BLANK_HASH)
    return bytes(data)


def _expected(store, kit, request, data, before):
    """Reconstruct the issued command from the protected live log and inventory."""
    _require(kit is not None and type(request) is st.Request and request.kit == kit
             and type(data) is bytes and type(request.address) is int
             and type(request.length) is int and f._identifier(request.journal_head,32))
    store._load()
    row = store.checkpoint
    _require(row.phase in (*f.PREFIX[:-1],"P1","P2") and row.issued is True
             and row.release is None and store._live is True and row.phase == request.phase
             and row.manifest == kit.manifest and row.number == kit.number
             and row.board == kit.target.board and row.attempt == request.attempt
             and row.challenge == request.challenge and store._pending == j._command(row.phase))
    address, value, destination = st._change(store)
    index = f.PREFIX.index(row.phase) if row.phase in f.PREFIX else 2 if row.phase=="P1" else 5
    offset, capacity = f.LAYOUT[index]
    _require(address == offset == request.address and data == value
             and 0 < len(data) == request.length <= capacity
             and request.destination == destination and address%f.PAGE == 0
             and address+capacity <= 1<<24 and capacity%f.PAGE == 0)
    command = j._frame(row,store._pending,j._media(before),store.pair,row.phase)
    _require(request.command == command and store._head == f.digest(
        request.journal_head + b"I" + pack("<I",len(command)) + command))
    source = before[address:address+len(data)]
    _require(f.digest(before) == request.snapshot and f.digest(source) == request.source
             and source != data and f.digest(data) == request.result
             and f.digest(f.inventory(kit.number,row.board,store.images)) == kit.manifest
             and f._matches(row.phase,before,store.images,store.pair))
    extent = (len(data)+f.PAGE-1)//f.PAGE*f.PAGE
    # A partial final sector may be rewritten only if all its slack is erased.
    _require(before[address+len(data):address+extent] == b"\xff"*(extent-len(data)))
    expected = before[:address]+data+before[address+len(data):]
    _require(f._matches(destination,expected,store.images,store.pair))
    return expected, data.ljust(extent,b"\xff")


def _dispatch(stub, request, padded, check):
    _require(stub.IS_STUB is True and stub.FLASH_SECTOR_SIZE == f.PAGE)
    if request.phase == "P1":
        _require((request.address,len(padded)) == f.LAYOUT[2] and not padded.strip(b"\xff"))
        stub.erase_region(request.address,len(padded))
        return
    # Avoid 16 KiB last-block padding overrunning S1 into NVS. FLASH_BEGIN
    # accepts the per-session block size (loader.py:1095-1128).
    stub.FLASH_WRITE_SIZE = f.PAGE
    blocks = stub.flash_begin(len(padded),request.address,encrypted_write=False,logging=False)
    _require(blocks == len(padded)//f.PAGE)
    for seq in range(blocks):
        check()
        block = padded[seq*f.PAGE:(seq+1)*f.PAGE]
        # The public flash_block retries failed sends. Issue its wire command
        # once (loader.py:1130-1151), without changing global retry settings.
        stub.check_command("F02 sector",stub.ESP_CMDS["FLASH_DATA"],
                           pack("<IIII",len(block),seq,0,0)+block,stub.checksum(block))
    check()
    # cmds.py:1509-1528 requires this barrier after the stub's early ACK.
    stub.flash_finish(reboot=False)


class _Memory:
    def __init__(self, stub, sizes, access, port, custody, store):
        self.stub, self.sizes, self.access = stub, sizes, access
        self.port, self.custody, self.store = port, custody, store
        self.thread = get_ident()
        self.live = True
        self.last_attempt = 0

    @contextmanager
    def _operation(self):
        _require(self.live and get_ident() == self.thread)
        self.live = False
        yield
        self.live = True

    def _held(self):
        _require(self.custody(self.access.plan.target) is True
                 and self.stub.IS_STUB is True and self.stub._port.is_open is True
                 and self.stub._port.baudrate == self.access.stub_baud
                 and r._usb_matches(self.access.plan.usb,self.port) is True)

    def _check(self):
        self._held()
        _guard(self.stub,self.sizes,self.access.plan,self.port,self.custody,self.access.stub_baud)

    def _read(self):
        self._check()
        data = _snapshot(self.stub)
        self._check()
        return data

    def read(self):
        with self._operation():
            return st.Reading(self.access.plan.target,self._read(),True,True,False,True)

    def compare_replace(self, request, replacement):
        with self._operation():
            _require(self.store is not None and type(request) is st.Request
                     and type(request.attempt) is int and self.last_attempt < request.attempt < 2**64)
            expected, padded = _expected(self.store,self.access.kit,request,replacement,self._read())
            self.last_attempt = request.attempt
            self._check()
            _dispatch(self.stub,request,padded,self._held)
            _require(self._read() == expected)


@contextmanager
def session(plan, owner, custody, *, store=None, kit=None, stub_baud=115200):
    """Use one exclusive prepared session. Without store + kit it is read-only."""
    port = _validate(plan,kit,store)
    access = Access(plan,kit,stub_baud=_baud(stub_baud))
    # Supply the already validated PnP IDs to loader.py:707-738. Never enumerate
    # ports from ESP32S3StubLoader.__init__ or invoke native USB watchdog setup.
    vid, pid = int(plan.usb.instance[8:12],16), int(plan.usb.instance[17:21],16)
    _require(vid != 0x303a and _EXCLUSIVE.acquire(blocking=False))
    try:
        _require(custody(plan.target) is True)
        r._consume(owner,access)
        _require(r._usb_matches(plan.usb,port) is True and custody(plan.target) is True)
        with r._rom(port,plan.usb) as (rom,sizes):
            _require(rom.IS_STUB is False and sizes.get(plan.jedec >> 16) == "32MB")
            rom.cache.update(usb_vid=vid,usb_pid=pid)
            rom.sync()
            _require(rom.sync_stub_detected is False)
            image = _pinned(rom)
            _guard(rom,sizes,plan,port,custody)
            stub = rom.run_stub(image)
            _require(stub.IS_STUB is True and stub._port is rom._port)
            _guard(stub,sizes,plan,port,custody)
            if access.stub_baud==921600:
                # esptool 5.3.1 loader.py:1546-1556. No retry or fallback.
                # pySerial 3.5 set_buffer_size drops the SetupComm result.
                # This is a driver request, not proof of the actual capacity.
                from serial import win32
                stream = stub._port
                handle = stream._port_handle
                _require(stream.is_open is True and handle not in (None,0,-1))
                _require(win32.SetupComm(handle,1<<20,4096) != 0)
                _require(stream is stub._port and stream._port_handle == handle
                         and stream.is_open is True and custody(plan.target) is True
                         and r._usb_matches(plan.usb,port) is True)
                stub.change_baud(access.stub_baud)
                _require(stub._port is rom._port and stub.IS_STUB is True)
                _guard(stub,sizes,plan,port,custody,access.stub_baud)
            stub.flash_set_parameters(f.SIZE)
            memory = _Memory(stub,sizes,access,port,custody,store)
            try:
                yield memory
            finally:
                memory.live = False
    finally:
        _EXCLUSIVE.release()


def capture(plan,owner,custody):
    """Exclusive double read to a new protected backup. No installation rights."""
    r._validate(plan)
    with session(plan,owner,custody) as memory:
        first = memory.read().flash
        _require(first == memory.read().flash)
    with plan.destination.open("x+b",buffering=0) as stream:
        j._append(stream,first)
    with plan.destination.open("rb") as stream:
        _require(stream.read(f.SIZE+1) == first)
    return f.digest(first)
