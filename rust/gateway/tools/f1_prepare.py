"""Once per protected, newly provisioned custody ledger, before identify.

The approver must independently confirm the CP210x identity and wiring,
DTR to GPIO0, RTS to EN, GPIO46 floating or low, no flow control or reset
on open/close, and the right to interrupt execution and check ROM mode.
USB descriptors alone do not establish these facts. The durable Prepare
receipt means an attempt was issued, never that it completed. On any
interruption stop and reconcile externally. Do not recreate the ledger.

With a live f1_authority.Authority, call prepare(Prepare(session, wiring),
owner). Only normal return confirms the ROM check. The same explicit
f1_readback.Identify session still needs its own authorization and the
separate probe authorization. No automatic handoff, readback, or retry.

Espressif ESP32-S3 Boot Mode Selection, Select Bootloader Mode and
Automatic Bootloader. esptool 5.3.1 reset.py ClassicReset.reset and
loader.py ESPLoader.sync, get_security_info, flash_spi_attach.
"""
from dataclasses import dataclass

import f1_install as f
import f1_modes as m
import f1_readback as r
from f1_journal import _require


@dataclass(frozen=True)
class Prepare:
    session: r.Identify
    wiring: bytes


def prepare(plan: Prepare, owner) -> r.Permit:
    """Perform one approved transition. Return its consumed receipt on success."""
    from f1_authority import Authority

    _require(type(owner) is Authority and type(plan) is Prepare
             and type(plan.session) is r.Identify)
    identity = plan.session
    port = r._port(identity.port,identity.usb)
    _require(identity.usb.instance.startswith("USB\\VID_10C4&PID_EA60\\"))
    for value in (identity.approval,identity.preparation,identity.custody,plan.wiring):
        _require(f._identifier(value,32))

    def check():
        _require(owner.custody(identity) is True
                 and r._usb_matches(identity.usb,port) is True)

    def live():
        _require(s.port == port and s.is_open is True and s.exclusive is True
                 and (s.baudrate,s.bytesize,s.parity,s.stopbits) == (115200,8,"N",1)
                 and not (s.xonxoff or s.rtscts or s.dsrdtr or s.dtr or s.rts))
        check()

    check()
    r._consume(owner,plan)
    receipt = owner.reread(1)
    _require(type(receipt) is r.Permit and receipt.plan == plan)
    check()
    s = m._serial()
    try:
        _require(s.is_open is False)
        s.port = port
        s.rts = s.dtr = False
        check()
        s.open()
        rom = m._sync_rom_once(s,check,live)
        info = rom.get_security_info(cache=False)
        flags,count = info["flags"],info["flash_crypt_cnt"]
        _require(type(info["chip_id"]) is int and info["chip_id"] == 9
                 and type(flags) is int and 0 <= flags < 2**32 and flags & 5 == 0
                 and type(count) is int and count == 0)
        live()
        rom.flash_spi_attach(0)  # Enable SPI pins before the separately approved JEDEC probe.
        live()
    finally:
        if s.is_open:
            s.close()
        _require(s.is_open is False)
    check()
    _require(owner.reread(1) == receipt)
    return receipt
