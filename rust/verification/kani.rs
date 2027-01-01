mod decoder;
use decoder::{decode, decode_body, DecodeError::*, Notification, Session};

fn session() -> Session {
    Session {
        device: kani::any(),
        selection: kani::any(),
        connection: kani::any(),
    }
}

#[kani::proof]
#[kani::unwind(16)]
fn header() {
    let buf: [u8; 255] = kani::any();
    let len: u8 = kani::any();
    let active = session();
    let present: bool = kani::any();
    let n = Notification {
        session: session(),
        service: kani::any(),
        characteristic: kani::any(),
        version: kani::any(),
        payload: &buf[..len as usize],
    };
    let result = decode(present.then_some(active), n);
    let reason = match () {
        _ if !present => NoSession,
        _ if active.device != n.session.device => WrongDevice,
        _ if active.selection != n.session.selection => StaleSelection,
        _ if active.connection != n.session.connection => StaleConnection,
        _ if n.service != 0x63462a4ac28c4ffd87a42d23a1c72581 => WrongService,
        _ if n.characteristic != 0x70bc767e7a1a430481ed14b9af54f7bd => WrongCharacteristic,
        _ if n.version != 1 => UnsupportedFormat,
        _ if len != 13 => WrongLength,
        _ => return,
    };
    assert!(result.err() == Some(reason), "header priority");
}

fn nonnegative_finite(word: u32) -> bool {
    word < 0x7f80_0000 || word == 0x8000_0000
}

#[kani::proof]
#[kani::unwind(16)]
fn fields() {
    let raw: [u8; 13] = kani::any();
    let active = session();
    let n = Notification {
        session: active,
        service: 0x63462a4ac28c4ffd87a42d23a1c72581,
        characteristic: 0x70bc767e7a1a430481ed14b9af54f7bd,
        version: 1,
        payload: &raw,
    };
    let result = decode(Some(active), n);
    let body = decode_body(raw);
    let dose = u32::from_be_bytes([raw[4], raw[3], raw[2], raw[1]]);
    let rate = u32::from_be_bytes([raw[8], raw[7], raw[6], raw[5]]);
    for output in [result, body] {
        if !nonnegative_finite(rate) {
            assert!(output.err() == Some(InvalidRate));
        } else if rate != 0x8000_0000 && rate > 0x447a_0000 {
            assert!(output.err() == Some(OverRange));
        } else if !nonnegative_finite(dose) {
            assert!(output.err() == Some(InvalidDose));
        } else {
            let Ok(s) = output else { panic!("rejected valid packet") };
            assert!(s.raw == raw);
            assert!(s.flags == raw[0], "flags byte");
            assert!(s.dose_msv.to_bits() == dose);
            assert!(s.rate_usvh.to_bits() == rate);
            let count = raw[9] as u32 + 256 * raw[10] as u32;
            assert!(s.pulses_2s as u32 == count);
            assert!(s.cps * 2.0 == count as f32);
            let battery = match raw[11] {
                b @ 0..=100 => Some(b),
                _ => None,
            };
            assert!(s.battery_pct == battery);
            assert!(s.temp_c as u8 == raw[12]);
        }
    }
}
