"""Explicit Windows ROM-only readback for an already prepared ESP32-S3.

No CLI, default target, discovery, reset, stub, flash/eFuse writer or retry.
A protected, external authority must bind the session, USB instance, driver
mapping, independently known board, approved JEDEC probe, ROM preparation
and private destination before opening. No inferencing of physical custody
from the COM name. An open can affect serial lines. The 0x9f probe uses
temporary SPI controller register writes. Never enable this on an unprepared
board. Readback alone does not approve firmware, installation or erase.
"""
from contextlib import contextmanager
from dataclasses import dataclass
from importlib.metadata import version
import os
from pathlib import Path
import re
import secrets
from struct import pack
from typing import Protocol

import f1_install as f
from f1_journal import _append, _require
from f1_stage import Target


@dataclass(frozen=True)
class Usb:
    instance: str  # exact PnP instance path, including VID/PID and serial
    driver: str    # authorized NT device name in SERIALCOMM


@dataclass(frozen=True)
class Plan:
    target: Target
    usb: Usb
    jedec: int
    destination: Path
    approval: bytes
    preparation: bytes
    jedec_approval: bytes


@dataclass(frozen=True)
class Identify:
    port: bytes
    usb: Usb
    approval: bytes
    preparation: bytes
    custody: bytes


@dataclass(frozen=True)
class Probe:
    session: Identify
    board: bytes
    flags: int
    crypt_count: int


@dataclass(frozen=True)
class Passport:
    board: bytes
    flags: int
    crypt_count: int
    jedec: int
    capacity: str


@dataclass(frozen=True)
class Permit:
    plan: Plan | Identify | Probe
    nonce: bytes
    sequence: int


class Authority(Protocol):
    def consume(self, plan: Plan | Identify | Probe, nonce: bytes) -> Permit | None:
        """Check all original evidence, custody, read and backup rights. Consume once."""
        ...

    def reread(self, sequence: int) -> Permit:
        """Protected confirmation of persistent consumption for this exact operation."""
        ...


def _usb_matches(usb, port):
    """Check only the named, currently present device. Never enumerate ports."""
    import ctypes
    import winreg

    node = ctypes.c_ulong()
    locate = ctypes.WinDLL("cfgmgr32").CM_Locate_DevNodeW
    locate.argtypes = [ctypes.POINTER(ctypes.c_ulong), ctypes.c_wchar_p, ctypes.c_ulong]
    locate.restype = ctypes.c_ulong
    if locate(ctypes.byref(node), usb.instance, 0) != 0:
        return False
    key = "SYSTEM\\CurrentControlSet\\Enum\\" + usb.instance + "\\Device Parameters"
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, key) as device:
        if winreg.QueryValueEx(device, "PortName") != (port,winreg.REG_SZ):
            return False
    with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE, r"HARDWARE\DEVICEMAP\SERIALCOMM") as mapping:
        if winreg.QueryValueEx(mapping, usb.driver) != (port,winreg.REG_SZ):
            return False
    # Reject process-local DOS aliases redirecting the approved name.
    query = ctypes.WinDLL("kernel32").QueryDosDeviceW
    query.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p, ctypes.c_ulong]
    query.restype = ctypes.c_ulong
    name = ctypes.create_unicode_buffer(1024)
    return bool(query(port,name,len(name))) and name.value == usb.driver


@contextmanager
def _rom(port, usb):
    _require(os.name == "nt" and version("esptool") == "5.3.1" and version("pyserial") == "3.5")
    from serial import Serial
    from esptool.cmds import DETECTED_FLASH_SIZES
    from esptool.targets.esp32s3 import ESP32S3ROM

    # Avoid ESPLoader.connect() reset strategy enumeration and S3 _post_connect()
    # watchdog writes. The target must already be in the ROM downloader.
    stream = Serial(port=None,baudrate=115200,timeout=3,exclusive=True)
    try:
        stream.port = port
        stream.rts = False
        stream.dtr = False
        _require(_usb_matches(usb,port) is True)
        stream.open()
        yield ESP32S3ROM(stream,baud=115200), DETECTED_FLASH_SIZES
    finally:
        stream.close()


def _port(port,usb):
    _require(type(usb) is Usb)
    _require(type(port) is bytes and re.fullmatch(rb"COM[1-9][0-9]{0,2}", port)
             and port != b"COM5")
    _require(type(usb.instance) is str and re.fullmatch(
        r"USB\\VID_[0-9A-F]{4}&PID_[0-9A-F]{4}(?:&MI_[0-9A-F]{2})?\\[A-Za-z0-9&._-]+",
        usb.instance))
    _require(type(usb.driver) is str and re.fullmatch(r"\\Device\\[A-Za-z0-9._-]+",usb.driver))
    return port.decode("ascii")


def _validate(plan):
    _require(type(plan) is Plan and type(plan.usb) is Usb and type(plan.target) is Target)
    t = plan.target
    _port(t.port,plan.usb)
    _require(f._identifier(t.board,6) and type(t.capacity) is int and t.capacity == f.SIZE
             and type(t.protection) is bytes and len(t.protection) == 5)
    for evidence in (t.custody,plan.approval,plan.preparation,plan.jedec_approval):
        _require(f._identifier(evidence,32))
    _require(type(plan.jedec) is int and 0 < plan.jedec < 0xffffff
             and plan.jedec & 255 not in (0,0x1f,255))
    path = plan.destination
    _require(isinstance(path,Path) and path.is_absolute() and path.parent.is_dir()
             and not path.exists() and not path.is_symlink() and path.resolve() == path
             and not str(path).startswith(("//","\\\\")) and ":" not in path.name)
    return t.port.decode("ascii")


def _identify(rom, sizes, plan, port):
    _require(_usb_matches(plan.usb,port) is True)
    info = rom.get_security_info(cache=False)
    _require(info["chip_id"] == 9 and info["flags"] & 5 == 0 and info["flash_crypt_cnt"] == 0)
    _require(pack("<IB",info["flags"],info["flash_crypt_cnt"]) == plan.target.protection)
    _require(bytes(rom.read_mac()) == plan.target.board)
    # esptool 5.3.1 loader.flash_id and cmds._get_flash_info (non-Adesto).
    _require(_usb_matches(plan.usb,port) is True)
    jedec = rom.flash_id(cache=False)
    _require(jedec == plan.jedec and sizes.get(jedec >> 16) == "32MB")


def _snapshot(rom):
    # Small calls bound the ROM's incremental bytes concatenation.
    out = bytearray()
    for address in range(0,f.SIZE,65536):
        chunk = rom.read_flash_slow(address,65536,None)
        _require(type(chunk) is bytes and len(chunk) == 65536)
        out.extend(chunk)
    return bytes(out)


def _consume(owner,plan):
    nonce = secrets.token_bytes(32)
    permit = owner.consume(plan,nonce)
    _require(type(permit) is Permit and type(permit.sequence) is int
             and 0 < permit.sequence < 2**64 and permit.plan == plan and permit.nonce == nonce)
    receipt = owner.reread(permit.sequence)
    _require(type(receipt) is Permit and receipt == permit)


def capture(plan: Plan, owner: Authority) -> bytes:
    """Two complete matching ROM reads to a new protected file. Return its SHA-256.

    The owner must ensure the ROM supports all addresses without additional
    initialization. Failure, address aliasing concerns or any mismatch require
    separate investigation. Never use the backup as proof of those prerequisites.
    """
    port = _validate(plan)
    _consume(owner,plan)
    _require(_usb_matches(plan.usb,port) is True)
    with _rom(port,plan.usb) as (rom,sizes):
        _require(_usb_matches(plan.usb,port) is True and rom.IS_STUB is False)
        rom.sync()
        _require(rom.sync_stub_detected is False)
        _identify(rom,sizes,plan,port)
        first = _snapshot(rom)
        _identify(rom,sizes,plan,port)
        _require(first == _snapshot(rom))
        _identify(rom,sizes,plan,port)
    with plan.destination.open("x+b",buffering=0) as stream:
        _append(stream,first)
    with plan.destination.open("rb") as saved:
        _require(saved.read(f.SIZE+1) == first)
    return f.digest(first)


def identify(plan: Identify, owner: Authority) -> Passport:
    """Read initial identity only. No flash contents or installation permission.

    Require a second consumed permit bound to the actual ROM identity before
    probing JEDEC. Unknown or protected modes stop before touching SPI.
    """
    _require(type(plan) is Identify)
    port = _port(plan.port,plan.usb)
    for evidence in (plan.approval,plan.preparation,plan.custody):
        _require(f._identifier(evidence,32))
    _consume(owner,plan)
    _require(_usb_matches(plan.usb,port) is True)
    with _rom(port,plan.usb) as (rom,sizes):
        _require(_usb_matches(plan.usb,port) is True and rom.IS_STUB is False)
        rom.sync()
        _require(rom.sync_stub_detected is False)

        def read_identity():
            _require(_usb_matches(plan.usb,port) is True)
            info = rom.get_security_info(cache=False)
            flags, count = info["flags"], info["flash_crypt_cnt"]
            _require(info["chip_id"] == 9 and flags & 5 == 0 and count == 0)
            board = bytes(rom.read_mac())
            _require(f._identifier(board,6))
            return Probe(plan,board,flags,count)

        probe = read_identity()
        _consume(owner,probe)
        _require(read_identity() == probe)
        jedec = rom.flash_id(cache=False)
        _require(type(jedec) is int and 0 < jedec < 0xffffff
                 and jedec & 255 not in (0,0x1f,255) and sizes.get(jedec >> 16))
        _require(read_identity() == probe)
        return Passport(probe.board,probe.flags,probe.crypt_count,jedec,sizes[jedec >> 16])
