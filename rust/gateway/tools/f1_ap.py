"""F1AP v1. Read-only page collector and structural replay.

The caller supplies a station-only authorized GET, independently saved input
bytes and windows, and an independent event/loss model. This module neither
selects a mode nor grants experimental credit for successful transport.
"""
from hashlib import sha256
from struct import pack, unpack_from

from f1_install import _crc
from f1_journal import Stop

UUIDS = bytes.fromhex("63462a4ac28c4ffd87a42d23a1c72581"
                      "70bc767e7a1a430481ed14b9af54f7bd")
MAGIC = b"F1AP\1\0\0\0"
RAW, WINDOW, BACK = 8192, 794624, 811008
TIMES, BLOCK, EXTRA, FINAL = 1486848, 1832448, 2016768, 2082304


def _check(ok):
    if not ok:
        raise Stop("F1AP evidence conflict")


def _crc_at(b, at):
    _check(_crc(b[:at]+bytes(4)+b[at+4:]) == b[at:at+4])


def collect(read, boot):
    """Return all bytes, including snapshots marked incomplete. Save before replay."""
    _check(type(boot) is int and 0 < boot < 2**64)
    buf = bytearray()
    for after in range(0, 4096, 63):
        page = read(boot if after else 0, after)
        n = min(63, 4096-after)
        _check(type(page) is bytes and len(page) == 128+512*n and page[:8] == MAGIC)
        _check(unpack_from("<4Q", page, 8) == (boot, after, n, 4096))
        _check(not any(page[84:128]))
        _crc_at(page, 80)
        if after == 0:
            evidence = page[40:80]
        _check(evidence == page[40:80])
        buf.extend(page[128:])
    _check(buf[:8] == MAGIC and unpack_from("<Q", buf, 8)[0] == boot)
    _check(evidence == buf[152:156]+bytes(4)+sha256(buf).digest())
    return bytes(buf)


def check_input(row, n, payload):
    _check(len(row) == 384 and type(payload) is bytes and len(payload) <= 40)
    _crc_at(row, 188)
    number, when, dev, selection, conn, source = unpack_from("<6Q", row)
    _check(number == n and all((dev, selection, conn, source)) and row[80:112] == UUIDS)
    handle, length, version, addr, code, flags = unpack_from("<HHBBBB", row, 112)
    _check(handle and length == len(payload) and version == 1 and addr <= 3)
    _check(row[120:160] == payload.ljust(40, b"\0"))
    _check(when <= unpack_from("<Q", row, 160)[0] <= when+1210000)
    if code:
        _check(code <= 14 and flags == 4 and not any(row[48:80]+row[168:188]+row[192:]))
    else:
        _check(flags == 7 and length == 13 and row[288:301] == payload)
        _check(row[48:64] == row[232:248] and row[72:80] == row[224:232])
        _check(row[8:16] == row[256:264] and row[40:48] == row[312:320])


def _roots(b, instance, generation, copy):
    _check(len(b) == 320 and b[:5] == b[64:69] == b"M1RT\1")
    _check(b[8:32] == b[72:96] == instance)
    _check(unpack_from("<Q", b, 32)[0]+1 == unpack_from("<Q", b, 96)[0] == generation)
    if copy:
        _check(b[5] == 1 and not b[69] and b[6:8] == b[70:72])
        _check(b[40:60] == b[104:124] and b[128:160] == b[160:192])
        _check(any(b[192:224]) and b[192:224] == b[224:256] and b[256:288] == b[288:])
    else:
        _check(not any(b[192:]))


def verify(buf, boot, instance, generation, inputs, windows, model):
    """Replay saved bytes against independent inputs, exact slots and model.

    model.event(seq, order, generation, mono_us, real_slot_or_none) supplies
    (128-byte body, status, 88-byte loss). model.final() supplies F1L1+interval.
    Authority, clock alignment and baseline verification remain external.
    """
    _check(type(buf) is bytes and len(buf) == 2**21 and buf[:8] == MAGIC)
    run, start, zero, end, tail, first, last, nr, nw, ne, nx, order, seq, dictionary, config = unpack_from("<15Q", buf, 8)
    flags, nd = unpack_from("<II", buf, 152)
    _check(run == boot != 0 and instance == buf[128:152] and first == generation != 0)
    _check(start <= zero <= start+120000000 and end == zero+3640000000 and tail == end+2000000)
    _check(flags == order == seq == 0 and dictionary and config and 0 < nd <= 15)
    _check(1871 <= nr == len(inputs) <= 1881 and nw == len(windows) == 62 and ne == 86400 and nx <= 128)
    _check(not any(buf[160+nd*512:RAW]+buf[RAW+nr*384:WINDOW]+buf[WINDOW+nw*256:BACK]))
    _check(not any(buf[BACK+nr*320:BACK+2048*320]+buf[BACK+(2048+nw)*320:TIMES]))
    _check(not any(buf[EXTRA+nx*512:FINAL]+buf[FINAL+3008:]))
    _check(first < last <= first+ne+2*(nr+nw)+nx)
    orders, roots, real = set(), set(), {}
    for i in range(nx):
        item = buf[EXTRA+i*512:EXTRA+(i+1)*512]
        g = unpack_from("<Q", item, 16)[0]
        if item[114] == 9:
            _check(item[116] in (2, 3, 4) and g not in roots)
            _roots(item[128:448], instance, g, False)
            roots.add(g)
        else:
            number = unpack_from("<Q", item, 72)[0]
            _check(item[114] == 3 and item[115] == 5 and 1 <= number <= ne and number not in real)
            real[number] = (g, item[256:448])
    previous = start
    for i in range(nr+nw):
        if i < nr:
            row = buf[RAW+i*384:RAW+(i+1)*384]
            check_input(row, i+1, inputs[i])
            _check(row[119] == 7)
            now = unpack_from("<Q", row, 8)[0]
            _check(previous <= now <= end)
            previous = now
            number, pos, g = unpack_from("<3Q", row, 48)
            j = i
        else:
            k = i-nr
            row = buf[WINDOW+k*256:WINDOW+(k+1)*256]
            _crc_at(row, 60)
            _check(row[64:] == windows[k])
            number, pos, g = unpack_from("<3Q", row)
            j = 2048+k
        _check(number == (i if i < nr else k)+1 and pos not in orders)
        _check(1 <= pos <= nr+nw+ne and first < g < last and not roots.intersection((g,g+1)))
        orders.add(pos)
        roots.update((g,g+1))
        dep = unpack_from("<I", row, len(row)-200)[0]
        _check(1 <= dep <= nd)
        d = buf[160+(dep-1)*512:160+dep*512]
        _check(d[114] == 6 and unpack_from("<2Q", d, 128) == (dictionary,config))
        _check(row[-192:-168] == instance and row[-168] == (1 if i < nr else 2))
        _check(row[-164:-160] == d[248:252])
        _roots(buf[BACK+320*j:BACK+320*(j+1)], instance, g+1, True)
    _check(all(first < g <= last for g in roots) and last-first-len(roots) == ne)
    positions = (n for n in range(1, nr+nw+ne+1) if n not in orders)
    generations = (n for n in range(first+1, last+1) if n not in roots)
    previous = start
    for i, (pos,g) in enumerate(zip(positions, generations, strict=True)):
        if i % 60 == 0:
            p0, g0 = pos, g
            bodies, results, losses = sha256(), sha256(), sha256()
        t = start + unpack_from("<I", buf, TIMES+4*i)[0]
        _check(previous <= t <= end)
        if i >= 60:
            _check(t-start >= unpack_from("<I", buf, TIMES+4*(i-60))[0]+1000000)
        previous = t
        actual_g, actual = real.get(i+1, (g, None))
        _check(actual_g == g)
        body, status, loss = model.event(i+1, pos, g, t, actual)
        _check(len(body) == 128 and len(loss) == 88)
        slot = pack("<II4Q8xQ5xBBx", 8, 1, i+1, pos, boot, t, config, 1, 128)+body
        _check(actual is None or actual == slot)
        bodies.update(slot)
        results.update(pack("<QQQII", i+1, pos, g, status, 0))
        losses.update(loss)
        if i % 60 == 59:
            d = BLOCK+128*(i//60)
            _check(buf[d:d+128] == pack("<4Q", p0, pos, g0, g)+bodies.digest()+results.digest()+losses.digest())
    _check(buf[FINAL:FINAL+3008] == model.final())
