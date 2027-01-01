"""F1.0 F02 offline recovery planner. No transport or write permission.

Input is an authenticated journal checkpoint and an independent, immutable
readback. Callers own durable evidence, approval, signature/profile checks,
and the live session. A row is a candidate for fresh confirmation only.
"""
from dataclasses import dataclass
from hashlib import sha256
from struct import pack, pack_into
from zlib import crc32

SIZE = 0x2000000
PAGE = 4096
PROTECTED = (3008 + 4665) * PAGE
# S1, W, service application, NVS, service loader, working loader.
LAYOUT = ((0x8000, PAGE), (0x40000, 0x500000), (0x540000, 0x500000),
          (0x9000, 0x6000), (0, 0x8000), (0, 0x8000))
PREFIX = ("P0.0", "P0.1", "P0.2", "P0.3", "P0.4", "S0")
TAIL = ("S3", "S4", "P1", "P2", "P3")
PAIR = {"Q0": "S1", "Q1": "S2.1", "Q3": "S2.3"}
BLANK_HASH = sha256(b"\xff" * SIZE).digest()


@dataclass(frozen=True)
class Journal:
    """Trusted input row before the last command, or settled checkpoint.

    issued means the command was durably marked for transmission. plan is
    SHA-256 of the saved 8192 bytes. registered requires independent proof
    of launch 1 for this operation and W. Missing evidence is not False.
    """
    number: int
    board: bytes
    manifest: bytes
    phase: str
    plan: bytes | None
    issued: bool = False
    release: bytes | None = None
    enter: bytes | None = None
    ready: bytes | None = None
    registered: bool = False
    attempt: int = 0
    challenge: bytes = b""


def digest(data):
    return sha256(data).digest()


def _identifier(value, size):
    return (type(value) is bytes and len(value) == size
            and value not in (bytes(size), b"\xff" * size))


def inventory(number, board, images):
    """Fixed-order binary inventory, including the pristine 32 MiB snapshot."""
    if (not _identifier(board, 6) or type(number) is not int or not 0 < number < 2**64
            or type(images) is not tuple or len(images) != len(LAYOUT)):
        raise ValueError("invalid inventory")
    result = pack("<8sQ6sII", b"F1INV1", number, board, 0, SIZE) + BLANK_HASH
    for (offset, capacity), blob in zip(LAYOUT, images):
        if (type(blob) is not bytes or not 0 < len(blob) <= capacity
                or blob == b"\xff" * len(blob)):
            raise ValueError("invalid object")
        result += pack("<II", offset, len(blob)) + digest(blob)
    if (len(images[3]) != 0x6000 or images[1] == images[2]
            or images[4].rstrip(b"\xff") == images[5].rstrip(b"\xff")):
        raise ValueError("inconsistent objects")
    return result


def _crc(data):
    crc = 0xffffffff
    for byte in data:
        crc ^= byte
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82f63b78 if crc & 1 else 0)
    return pack("<I", crc ^ 0xffffffff)


def _seal(page):
    page[60:64] = _crc(page)
    return bytes(page)


def identity(board, instance, area, medium):
    """Canonical initial M1ID v3 pair, identity_page.rs and volume.rs."""
    if (not _identifier(board, 6) or not _identifier(instance, 24)
            or not _identifier(area, 24) or not _identifier(medium, 16) or area == instance):
        raise ValueError("invalid identity")
    pages = []
    for bank in range(2):
        p = bytearray(PAGE)
        pack_into("<4sBBHQ", p, 0, b"M1ID", 3, bank, 216, 1)
        p[64:88] = instance
        p[112] = p[120] = p[160] = p[184] = 1
        p[168:184] = medium
        p[185:191] = board
        p[192:216] = area
        pages.append(_seal(p))
    return b"".join(pages)


def root(pair):
    """Initial Protected 2, volume::finish and afm_store::provision."""
    p = bytearray(PAGE)
    pack_into("<4sB3x24sQHIHIHBB", p, 0, b"M1RT", 1, pair[64:88], 1,
              65535, 0, 65535, 0, 1, 0, 1)
    # status::initialize, batch::END, registration::initialize, catalog::initialize
    pages = (97965 + 1007) // 1008
    p[64:70] = b"M1ST" + bytes((1, pages))
    p[72:128] = pair[128:184]
    p[144:144+pages+16] = bytes(range(pages+16))
    reg = 64 + 208 + pages*12 + 2*24
    pack_into("<4sB3x24s", p, reg, b"M1NO", 1, pair[64:88])
    pack_into("<4sB", p, reg + 80 + 64*12, b"M1SC", 1)
    return _seal(p)


def selection(w):
    """otadata::initial, slot 0, VALID, operation 0."""
    row = bytearray(pack("<I4sQ4sII", 1, b"M1S1", 0, _crc(w), 0, 2))
    row[20:24] = _crc(row)
    return bytes(row) + pack("<I", crc32(row[:4], 0xffffffff))


def acceptance(w):
    """update_log::initialize, F1 working profile only."""
    row = pack("<8s32sQQ4s32s32x", b"M1UJ01S1", b"af-f1-s1-n32", 1, 0, b"A\0\xff\0", w)
    return row + _crc(row) + b"M1UPDATE-COMMIT!"


def _matches(row, flash, images, pair):
    # Compare every gap and erased tail, including outside Media.
    segments = []
    k = PREFIX.index(row) if row in PREFIX else 5
    for i in range(k):
        if i == 2 and row in ("P2", "P3"):
            continue
        segments.append((LAYOUT[i][0], images[5 if i == 4 and row == "P3" else i]))
    if row in TAIL or row in ("Q1", "Q3"):
        segments.append((PROTECTED + 70*PAGE, pair[:PAGE]))
    if row in TAIL or row == "Q3":
        segments.append((PROTECTED + 102*PAGE, pair[PAGE:]))
    if row in TAIL:
        segments.append((PROTECTED + 2*PAGE, root(pair)))
        w = digest(images[1])
        if row != "S3":
            segments.append((0x10000, selection(w)))
        if row.startswith("P"):
            segments.append((0x23000, acceptance(w)))
    pos = 0
    for offset, blob in sorted(segments):
        if not flash.startswith(blob, offset) or flash.count(b"\xff", pos, offset) != offset-pos:
            return False
        pos = offset + len(blob)
    return flash.count(b"\xff", pos) == SIZE-pos


def _boundaries(j):
    """Possible durable boundaries after the executor has stopped. No replay."""
    row = j.phase
    if row in PREFIX[:-1]:
        i = PREFIX.index(row)
        return PREFIX[i:i+1+int(j.issued)]
    if row == "S0":
        return ("Q0",) if j.issued else ("S0",)
    if row in PAIR:
        return (row,)
    if row in PAIR.values():
        start = tuple(PAIR.values()).index(row)
        choices = (*PAIR, "S3")
        return choices[start:] if j.issued else choices[start:start+1]
    if row in TAIL:
        i = TAIL.index(row)
        return TAIL[i:i+1+int(j.issued)]
    return ()


def _released(j, w, pair):
    if (j.phase != "P3" or not j.issued or type(j.attempt) is not int
            or not 0 < j.attempt < 2**64 or type(j.challenge) is not bytes
            or len(j.challenge) != 32):
        return "X"

    def event(label, boot):
        return pack("<8sQQ32s6s2x32s24sQ", label, j.number, j.attempt, j.challenge,
                    j.board, w, pair[64:88], boot)

    if j.release != event(b"RELEASE", 1):
        return "X"
    if j.enter is not None and j.enter != event(b"ENTER", 0):
        return "X"
    if j.ready is not None:
        return "W3" if j.enter and j.registered and j.ready == event(b"READY", 1) else "X"
    return "W2" if j.enter or j.registered else "W1"


def recover(j, *, board, manifest, images, flash, pair, exclusive, held, running, prepared=False):
    """Select an F02 row after independent readback. X stops all actions.

    prepared means verified, live pair-v1 in the same attempt, never restored
    from disk. P0.k selects object k, Qm and S2.m carry the exact bank mask.
    No row substitutes for authorization, a fresh challenge or the P3 survey.
    """
    if running is True:
        return "WAIT"
    if (running is not False or exclusive is not True or not isinstance(j, Journal)
            or type(j.phase) is not str or type(j.issued) is not bool
            or type(j.registered) is not bool or type(prepared) is not bool
            or type(board) is not bytes or board != j.board or type(manifest) is not bytes):
        return "X"
    try:
        if inventory(j.number, j.board, images) != manifest or digest(manifest) != j.manifest:
            return "X"
        if j.phase in PREFIX and not (j.phase == "S0" and j.issued):
            if pair is not None or j.plan is not None:
                return "X"
        elif (type(pair) is not bytes or len(pair) != 2*PAGE or digest(pair) != j.plan
              or identity(board, pair[64:88], pair[192:216], pair[168:184]) != pair):
            return "X"
    except ValueError:
        return "X"
    if j.release is not None:
        return "X" if prepared else _released(j, digest(images[1]), pair)
    if (j.enter is not None or j.ready is not None or j.registered or held is not True
            or type(flash) is not bytes or len(flash) != SIZE):
        return "X"
    for row in _boundaries(j):
        if _matches(row, flash, images, pair):
            if prepared:
                return PAIR[row] if row in PAIR and row == j.phase else "X"
            return row
    return "X"
