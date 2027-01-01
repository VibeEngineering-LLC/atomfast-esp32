//! UUIDs are numeric values in canonical display order, not BLE wire order.

pub const SERVICE: u128 = 0x63462a4a_c28c_4ffd_87a4_2d23a1c72581;
pub const CHARACTERISTIC: u128 = 0x70bc767e_7a1a_4304_81ed_14b9af54f7bd;

/// Assigned by the adapter. Never recycle a token while callbacks can still arrive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub device: u64,
    pub selection: u64,
    pub connection: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Notification<'a> {
    /// Captured when subscribing, not when dequeuing the notification.
    pub session: Session,
    pub service: u128,
    pub characteristic: u128,
    /// Format identifier supplied by the adapter, separate from the flags.
    pub version: u8,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub raw: [u8; 13],
    pub flags: u8,
    pub dose_msv: f32,
    pub rate_usvh: f32,
    pub pulses_2s: u16,
    pub cps: f32,
    pub battery_pct: Option<u8>,
    pub temp_c: i8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    NoSession,
    WrongDevice,
    StaleSelection,
    StaleConnection,
    WrongService,
    WrongCharacteristic,
    UnsupportedFormat,
    WrongLength,
    InvalidRate,
    OverRange,
    InvalidDose,
}

/// Decode one notification. Serialize selection changes with this call and
/// publication of its result. An error never supplies a replacement reading.
pub fn decode(active: Option<Session>, event: Notification<'_>) -> Result<Sample, DecodeError> {
    use DecodeError::*;

    let selected = active.ok_or(NoSession)?;
    if selected.device != event.session.device {
        return Err(WrongDevice);
    }
    if selected.selection != event.session.selection {
        return Err(StaleSelection);
    }
    if selected.connection != event.session.connection {
        return Err(StaleConnection);
    }
    if event.service != SERVICE {
        return Err(WrongService);
    }
    if event.characteristic != CHARACTERISTIC {
        return Err(WrongCharacteristic);
    }
    if event.version != 1 {
        return Err(UnsupportedFormat);
    }

    let raw: [u8; 13] = event.payload.try_into().map_err(|_| WrongLength)?;
    decode_body(raw)
}

/// Stored packets have already passed the subscription checks. Do not
/// invent live session tokens when replaying an immutable format-1 slot.
pub(crate) fn decode_body(raw: [u8; 13]) -> Result<Sample, DecodeError> {
    use DecodeError::*;
    let rate_usvh = f32::from_le_bytes([raw[5], raw[6], raw[7], raw[8]]);
    if !rate_usvh.is_finite() || rate_usvh < 0.0 {
        return Err(InvalidRate);
    }
    // Compatibility filter, not a statement of the instrument's measuring range.
    if rate_usvh > 1000.0 {
        return Err(OverRange);
    }
    let dose_msv = f32::from_le_bytes([raw[1], raw[2], raw[3], raw[4]]);
    if !dose_msv.is_finite() || dose_msv < 0.0 {
        return Err(InvalidDose);
    }

    let pulses_2s = u16::from_le_bytes([raw[9], raw[10]]);
    Ok(Sample {
        raw,
        flags: raw[0],
        dose_msv,
        rate_usvh,
        pulses_2s,
        cps: f32::from(pulses_2s) / 2.0,
        battery_pct: (raw[11] <= 100).then_some(raw[11]),
        temp_c: raw[12] as i8,
    })
}
