use super::decoder::{decode, DecodeError::*, Notification, Sample, Session, CHARACTERISTIC, SERVICE};

const SELECTED: Session = Session { device: 17, selection: 3, connection: 8 };
const FRAME: [u8; 13] = [0, 0xee, 0xee, 0xe1, 0x3c, 7, 0x7a, 0xba, 0x3d, 38, 0, 64, 25];

fn event(payload: &[u8]) -> Notification<'_> {
    Notification {
        session: SELECTED,
        service: 0x63462a4ac28c4ffd87a42d23a1c72581,
        characteristic: 0x70bc767e7a1a430481ed14b9af54f7bd,
        version: 1,
        payload,
    }
}

fn read(bytes: &[u8]) -> Sample {
    decode(Some(SELECTED), event(bytes)).unwrap()
}

fn reject(n: Notification<'_>, reason: super::decoder::DecodeError) {
    assert_eq!(decode(Some(SELECTED), n), Err(reason));
    assert_eq!(read(&FRAME).raw, FRAME);
}

#[test]
fn original_and_owned_copy() {
    let mut input = FRAME;
    let s = read(&input);
    assert_eq!(input, FRAME);
    input.fill(0);
    assert_eq!(s.raw, FRAME);
    assert_eq!(s.dose_msv.to_bits(), 0x3ce1eeee);
    assert_eq!(s.rate_usvh.to_bits(), 0x3dba7a07);
    assert_eq!((s.flags, s.pulses_2s, s.cps), (0, 38, 19.0));
    assert_eq!((s.battery_pct, s.temp_c), (Some(64), 25));
    let zero = read(&input);
    assert_eq!(zero, Sample {
        raw: [0; 13], flags: 0, dose_msv: 0.0, rate_usvh: 0.0,
        pulses_2s: 0, cps: 0.0, battery_pct: Some(0), temp_c: 0,
    });
}

#[test]
fn length_and_format() {
    let mut buf = [0; 255];
    buf[..13].copy_from_slice(&FRAME);
    for len in 0..=255 {
        if len != 13 {
            reject(event(&buf[..len]), WrongLength);
        }
    }
    for version in 0..=255 {
        if version != 1 {
            reject(Notification { version, ..event(&FRAME) }, UnsupportedFormat);
        }
    }
}

#[test]
fn priority_and_recovery() {
    let mut bytes = [0; 14];
    for start in [1, 5] {
        bytes[start..start + 4].copy_from_slice(&(-1f32).to_le_bytes());
    }
    let mut n = event(&bytes);
    n.session = Session { device: 18, selection: 2, connection: 7 };
    n.service = SERVICE.swap_bytes();
    n.characteristic = CHARACTERISTIC.swap_bytes();
    n.version = 2;
    assert_eq!(decode(None, n), Err(NoSession));
    reject(n, WrongDevice);
    n.session.device = 17;
    reject(n, StaleSelection);
    n.session.selection = 3;
    reject(n, StaleConnection);
    n.session.connection = 8;
    reject(n, WrongService);
    n.service = SERVICE;
    reject(n, WrongCharacteristic);
    n.characteristic = CHARACTERISTIC;
    reject(n, UnsupportedFormat);
    n.version = 1;
    reject(n, WrongLength);
    reject(event(&bytes[..13]), InvalidRate);
    bytes[5..9].copy_from_slice(&1001f32.to_le_bytes());
    reject(event(&bytes[..13]), OverRange);
    bytes[5..9].fill(0);
    reject(event(&bytes[..13]), InvalidDose);
    bytes[1..5].fill(0);
    assert_eq!(read(&bytes[..13]).raw, [0; 13]);
}

#[test]
fn isolated_route_changes() {
    let n = event(&FRAME);
    let mut bad = n;
    bad.session.device += 1;
    reject(bad, WrongDevice);
    bad = n;
    bad.session.selection += 1;
    reject(bad, StaleSelection);
    reject(Notification { service: SERVICE ^ 1, ..n }, WrongService);
    reject(Notification { characteristic: CHARACTERISTIC ^ 1, ..n }, WrongCharacteristic);
    reject(Notification { service: SERVICE.swap_bytes(), ..n }, WrongService);
    reject(Notification { characteristic: CHARACTERISTIC.swap_bytes(), ..n }, WrongCharacteristic);
    let next = Session { connection: 9, ..SELECTED };
    assert_eq!(decode(Some(next), n), Err(StaleConnection));
    let zero = Notification { session: next, ..event(&[0; 13]) };
    let empty = read(&[0; 13]);
    assert_eq!(decode(Some(next), zero), Ok(empty));
    let mut unknown = [0; 13];
    unknown[11] = 255;
    assert_eq!(decode(Some(next), Notification { payload: &unknown, ..zero }),
               Ok(Sample { raw: unknown, battery_pct: None, ..empty }));
    let mut over = FRAME;
    over[5..9].copy_from_slice(&0x447a0001u32.to_le_bytes());
    assert_eq!(decode(Some(next), Notification { payload: &over, ..zero }), Err(OverRange));
    assert_eq!(decode(Some(next), zero), Ok(empty));
    assert_eq!(decode(None, zero), Err(NoSession));
    let fresh = Session { device: 17, selection: 4, connection: 10 };
    assert_eq!(decode(Some(fresh), zero), Err(StaleSelection));
    assert_eq!(decode(Some(fresh), Notification { session: fresh, ..n }), Ok(read(&FRAME)));
}

#[test]
fn floating_point_boundaries() {
    for start in [1, 5] {
        let mut bytes = FRAME;
        let mut set = |bits: u32| {
            bytes[start..start + 4].copy_from_slice(&bits.to_le_bytes());
            bytes
        };
        for bits in [0, 0x80000000, 1] {
            let input = set(bits);
            let s = read(&input);
            assert_eq!(s.raw, input);
            assert_eq!(if start == 1 { s.dose_msv } else { s.rate_usvh }.to_bits(), bits);
        }
        for bits in [0x80000001, 0xbf800000, 0x7f800000, 0xff800000,
                     0x7fc00001, 0x7f800001, 0xffc00001] {
            reject(event(&set(bits)), if start == 1 { InvalidDose } else { InvalidRate });
        }
        if start == 1 {
            assert_eq!(read(&set(0x7f7fffff)).dose_msv, f32::MAX);
        } else {
            for bits in [0x4479ffff, 0x447a0000] {
                assert_eq!(read(&set(bits)).rate_usvh.to_bits(), bits);
            }
            for bits in [0x447a0001, 0x7f7fffff] {
                reject(event(&set(bits)), OverRange);
            }
        }
    }
}

#[test]
fn byte_fields_are_independent() {
    let original = read(&FRAME);
    for b in 0..=255u8 {
        for index in [0, 11, 12] {
            let mut expected = original;
            expected.raw[index] = b;
            match index {
                0 => expected.flags = b,
                11 => expected.battery_pct = if b > 100 { None } else { Some(b) },
                _ => expected.temp_c = i8::from_le_bytes([b]),
            }
            assert_eq!(read(&expected.raw), expected);
        }
    }
    let s = read(&[0,0,0,0,0,0,0,0,0,255,255,100,246]);
    assert_eq!((s.pulses_2s, s.cps, s.battery_pct, s.temp_c), (65535, 32767.5, Some(100), -10));
}

#[test]
fn pulse_count_is_little_endian() {
    let mut bytes = FRAME;
    for high in 0..=255u16 {
        for low in 0..=255u16 {
            bytes[9] = low as u8;
            bytes[10] = high as u8;
            let s = read(&bytes);
            let expected = low + 256 * high;
            assert_eq!(s.pulses_2s, expected);
            assert_eq!(s.cps * 2.0, f32::from(expected));
            assert_eq!(s.raw, bytes);
        }
    }
}
