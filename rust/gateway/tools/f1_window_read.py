"""Bounded F02 reads on an already authorized, verified S3 RAM stub.

No port open, retries, configuration changes or fallback. The caller owns
exclusive access, timeouts, identity and custody. Discard the session on
any error. MD5 checks wire integrity only, not image authenticity.

Espressif Serial Protocol, Read Flash (four fields and cumulative ACK):
https://docs.espressif.com/projects/esptool/en/latest/esp32s3/advanced-topics/serial-protocol.html#read-flash
esptool 5.3.1 loader.py:1596-1634 uses 4096 and 64 for the last two words.
"""
from hashlib import md5
from struct import pack

from f1_install import SIZE
from f1_journal import _require


_SECTION = 65536
_PACKET = 1024


def _frame(stub, size):
    data = stub.read()
    _require(type(data) in (bytes,bytearray) and len(data)==size)
    return bytes(data)


def read_window(stub, address, length):
    """Return exactly length bytes or raise. Each section has a fresh digest."""
    _require(type(address) is int and type(length) is int
             and 0 <= address < SIZE and 0 < length <= SIZE-address)
    _require(stub.IS_STUB is True and stub.CHIP_NAME=="ESP32-S3"
             and stub.ESP_CMDS["READ_FLASH"]==0xd2)
    output = bytearray()
    for offset in range(0,length,_SECTION):
        count = min(_SECTION,length-offset)
        # Offset, transfer length, maximum packet bytes, max packets in flight.
        stub.check_command("read flash",0xd2,pack("<IIII",address+offset,count,_PACKET,1))
        checksum = md5()
        received = 0
        while received < count:
            part = _frame(stub,min(_PACKET,count-received))
            checksum.update(part)
            output.extend(part)
            received += len(part)
            stub.write(pack("<I",received))
        _require(_frame(stub,16)==checksum.digest())
    _require(len(output)==length)
    return bytes(output)
