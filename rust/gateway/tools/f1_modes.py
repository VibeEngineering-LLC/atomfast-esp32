"""One CP210x UART handoff, with no automatic discovery, retry or fallback.

Only for an independently verified classic auto-reset circuit with DTR/IO0,
RTS/EN and no hardware flow control or reset on port open/close. USB IDs
alone never establish wiring. The protected owner must check the wiring
record, exact startup preamble, current stopped ROM snapshot and mode
authorization, including durable RELEASE issuance for P3, under the same
exclusive lease as f1_transport. Close every ROM reader before calling.
The caller serializes access and uses a context manager around WireBoot.
"""
from dataclasses import dataclass
from struct import pack, unpack
from time import sleep

import f1_install as f
import f1_readback as r
from f1_journal import _require
from f1_stage import Kit, Target
from f1_wire import now_us


@dataclass(frozen=True)
class Plan:
    kit: Kit
    usb: r.Usb
    wiring: bytes   # verified circuit and driver evidence digest
    head: bytes     # exact durable journal head for the authorized transition
    release: bytes = b""  # empty only for service -> ROM
    preamble: bytes = b""  # exact known bytes, never scan to a magic prefix


def _checked_serial(base,win):
    # pyserial 3.5 serialwin32.py discards both EscapeCommFunction return values.
    class Checked(base):
        def _update_rts_state(self):
            action = win.SETRTS if self._rts_state else win.CLRRTS
            _require(win.EscapeCommFunction(self._port_handle,action))

        def _update_dtr_state(self):
            action = win.SETDTR if self._dtr_state else win.CLRDTR
            _require(win.EscapeCommFunction(self._port_handle,action))

    return Checked


def _serial():
    _require(r.os.name == "nt" and r.version("pyserial") == "3.5"
             and r.version("esptool") == "5.3.1")
    from serial import Serial, win32
    return _checked_serial(Serial,win32)(port=None,baudrate=115200,exclusive=True,
                                         timeout=0.5,write_timeout=0.5)


def _rom(stream):
    from esptool.targets.esp32s3 import ESP32S3ROM
    return ESP32S3ROM(stream,baud=115200)


def _validate(p):
    _require(type(p) is Plan and type(p.kit) is Kit and type(p.kit.target) is Target)
    k,t = p.kit,p.kit.target
    port = r._port(t.port,p.usb)
    _require(p.usb.instance.startswith("USB\\VID_10C4&PID_EA60\\"))
    _require(f._identifier(t.board,6) and type(t.capacity) is int and t.capacity == f.SIZE
             and type(t.protection) is bytes and len(t.protection) == 5
             and not (t.protection[0] & 5) and t.protection[4] == 0)
    _require(type(k.number) is int and 0 < k.number < 2**64 and k.original == f.BLANK_HASH)
    for item in (p.wiring,p.head,t.custody,k.manifest,k.original,k.approval,k.recovery,k.signatures):
        _require(f._identifier(item,32))
    _require(type(p.preamble) is bytes and len(p.preamble) < 5760)
    _require(type(p.release) is bytes and len(p.release) in (0,128))
    if p.release:
        tag,n,a,c,b,w,i,g = unpack("<8sQQ32s6s2x32s24sQ",p.release)
        _require(tag == b"RELEASE\0" and n == k.number and a > 0 and b == t.board
                 and p.release[62:64] == bytes(2) and g == 1 and f._identifier(c,32)
                 and f._identifier(w,32) and f._identifier(i,24))
    return port


def _rts(s, level):
    # esptool 5.3.1 reset.py ResetStrategy._setRTS, Windows control-line refresh.
    s.setRTS(level)
    s.setDTR(s.dtr)


def _classic_reset(s,check):
    # reset.py ClassicReset.reset, DEFAULT_RESET_DELAY, flow_control=False.
    s.setDTR(False)
    _rts(s,True)
    sleep(0.1)
    check()
    s.setDTR(True)
    _rts(s,False)
    sleep(0.05)
    s.setDTR(False)


def _sync_rom_once(s,check,live):
    """One physical reset and one SYNC. Quiet time is not proof of ROM."""
    live()
    rom = _rom(s)
    _require(rom.IS_STUB is False)
    rom.cache.update(usb_vid=0x10c4,usb_pid=0xea60)
    live()
    s.reset_input_buffer()
    _classic_reset(s,check)
    live()
    # esptool 5.3.1 loader.py _connect_attempt may send SYNC five
    # times even with attempts=1. Allow the four 50 ms inter-SYNC gaps
    # up front instead and drain boot traffic only. Never call connect().
    sleep(0.2)
    for _ in range(4):
        live()
        queued = s.in_waiting
        _require(type(queued) is int and 0 <= queued <= 4096)
        if queued:
            _require(len(s.read(queued)) == queued)
        sleep(0.05)
        live()
        if not s.in_waiting:
            break
    else:
        _require(False)
    rom.flush_input()  # reset both the UART queue and SLIP reader
    s.reset_output_buffer()
    live()
    _require(s.in_waiting == 0)
    rom.sync()
    _require(rom.sync_stub_detected is False)
    live()
    return rom


class Modes:
    def __init__(self, plan: Plan, owner):
        self.plan,self.owner = plan,owner
        self.port = _validate(plan)
        self.state = "new"
        self.stream = None

    def __enter__(self):
        _require(self.state == "new")
        return self

    def __exit__(self,*exc):
        self.close()

    def close(self):
        self.state = "closed"
        if self.stream is not None:
            s,self.stream = self.stream,None
            if s.is_open:
                s.close()
            _require(s.is_open is False)

    def _check(self):
        _require(self.owner.custody(self.plan.kit.target) is True)
        _require(r._usb_matches(self.plan.usb,self.port) is True)

    def _live(self):
        s = self.stream
        _require(s.port == self.port and s.is_open is True and s.exclusive is True
                 and (s.baudrate,s.bytesize,s.parity,s.stopbits) == (115200,8,"N",1)
                 and not (s.xonxoff or s.rtscts or s.dsrdtr or s.dtr or s.rts))
        self._check()

    def _start(self):
        _require(self.state == "new")
        self.state = "spent"
        r._consume(self.owner,self.plan)
        s = self.stream = _serial()
        try:
            s.port = self.port
            s.rts = s.dtr = False
            self._check()
            s.open()
            self._live()
            # reset.py HardReset.reset, external UART branch, no retry loop.
            _rts(s,True)
            sleep(0.1)
            s.reset_input_buffer()
            self._check()
            origin = now_us()  # command to release EN, before S1
            _rts(s,False)
            if self.plan.preamble:
                _require(s.read(len(self.plan.preamble)) == self.plan.preamble)
            self._live()
            return s,origin
        except BaseException:
            self.close()
            raise

    def enter_service(self,kit):
        _require(type(kit) is Kit and kit == self.plan.kit and not self.plan.release)
        stream,_ = self._start()
        self.state = "service"
        return stream

    def boot(self,release):
        _require(type(release) is bytes and release and release == self.plan.release)
        return self._start()

    def hold(self):
        _require(self.state == "service")
        self.state = "spent"
        s,t = self.stream,self.plan.kit.target
        try:
            rom = _sync_rom_once(s,self._check,self._live)
            info = rom.get_security_info(cache=False)
            _require(info["chip_id"] == 9 and bytes(rom.read_mac()) == t.board
                     and pack("<IB",info["flags"],info["flash_crypt_cnt"]) == t.protection)
            self._live()
            rom.flash_spi_attach(0)  # The service-to-ROM reset loses SPI pin setup.
            self._live()
        finally:
            self.close()
        self._check()
        return t
