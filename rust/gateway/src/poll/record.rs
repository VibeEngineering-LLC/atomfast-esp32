//! First AFM1-R1 registration of a complete M1 environmental sample.
//! No I/O or allocation. The writer owns admission, ordering and publication.
use super::{turn::Event, Binding, Sensor};
use atomfast_core::{
    afm::Slot,
    channel::{self, Channel, Group, Input, Raw, Set, Source},
    raw::Timestamp,
};

/// Snapshot resolved by the owner before registration or replay. The immutable
/// catalog must bind this exact source and configuration to the sensor (including
/// bus, physical identity and period), channel order, units and correction set.
/// Neither the poll token nor the full dictionary revision fits in the slot.
/// Check the clock evidence for this boot and sample time before supplying UTC.
#[derive(Clone, Copy, Debug)]
pub struct Context<'s, 'a> {
    pub binding: Binding,
    /// Poll generation, independent of the stored settings revision.
    pub revision: u64,
    pub source: Source,
    pub channels: &'s [Channel],
    pub dictionary_index: u32,
    pub config_revision: u64,
    pub seq: u64,
    pub registration_order: u64,
    pub boot: u64,
    pub read_us: u64,
    pub timestamp: Timestamp,
    pub correction_revision: u64,
    pub corrections: Option<Set<'s, 'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Rejected,
    Context,
    InvalidSlot,
    Correction(channel::Error),
}

impl<'a> Context<'_, 'a> {
    fn check(&self) -> Result<(), Error> {
        use Channel::*;
        let matches = match self.binding.sensor {
            Sensor::IndoorSht45 | Sensor::OutdoorSht45 => matches!(
                self.channels,
                [Temperature, Humidity] | [Humidity, Temperature]
            ),
            Sensor::Scd43 => self.channels == [Co2],
            Sensor::Bmp580 => self.channels == [Pressure],
        };
        if self.dictionary_index == 0
            || self.source.instance == [0; 24]
            || self.source.instance == [0xff; 24]
            || self.source.stream == 0
            || self.seq == 0
            || self.registration_order == 0
            || self.boot == 0
            || self.config_revision == 0
            || !matches
        {
            return Err(Error::Context);
        }
        Ok(())
    }

    fn correct(&self, rows: &[Input]) -> Result<Group<'a>, Error> {
        channel::correct(
            self.source,
            self.seq,
            self.channels,
            rows,
            self.correction_revision,
            self.corrections,
        )
        .map_err(Error::Correction)
    }

    fn header(&self) -> [u8; 96] {
        let mut b = [0; 96];
        b[..24].copy_from_slice(&self.source.instance);
        b[24] = 3;
        b[28..32].copy_from_slice(&self.dictionary_index.to_le_bytes());
        b[32..36].copy_from_slice(&self.source.stream.to_le_bytes());
        b[36..40].copy_from_slice(&1u32.to_le_bytes());
        b[40..48].copy_from_slice(&self.seq.to_le_bytes());
        b[48..56].copy_from_slice(&self.registration_order.to_le_bytes());
        b[56..64].copy_from_slice(&self.boot.to_le_bytes());
        b[64..72].copy_from_slice(&self.read_us.to_le_bytes());
        let (quality, utc) = match self.timestamp {
            Timestamp::Unknown => (0, 0),
            Timestamp::Rtc(t) => (1, t),
            Timestamp::Ntp(t) => (2, t),
            Timestamp::Browser(t) => (3, t),
            Timestamp::Derived(t) => (4, t),
        };
        b[72..80].copy_from_slice(&utc.to_le_bytes());
        b[80..88].copy_from_slice(&self.config_revision.to_le_bytes());
        b[88] = u8::from(quality != 0);
        b[92] = quality;
        b[93] = 1;
        b[94..96].copy_from_slice(&64u16.to_le_bytes());
        b
    }
}

/// Only a verified sample may generate a slot. No registration on rejection
/// or missing dependencies. Retain the event and the original context for retry.
pub fn encode(event: &Event, ctx: &Context<'_, '_>) -> Result<Slot, Error> {
    let checked = |binding, revision, read_us, rows: &[Input]| {
        if (binding, revision, read_us) != (ctx.binding, ctx.revision, ctx.read_us) {
            return Err(Error::Context);
        }
        ctx.check()?;
        ctx.correct(rows)
    };
    let group = match event {
        Event::Rejected(..) => return Err(Error::Rejected),
        Event::Sht45(s) => checked(s.binding, s.revision, s.read_us, &s.inputs()),
        Event::Scd43(s) => checked(s.binding, s.revision, s.read_us, &s.inputs()),
        Event::Bmp580(s) => checked(s.binding, s.revision, s.read_us, &s.inputs()),
    }?;
    let mut slot = [0; 192];
    slot[..96].copy_from_slice(&ctx.header());
    slot[96..160].copy_from_slice(&group.body);
    Ok(slot)
}

/// Read only this writer's complete, valid, version-one samples. The caller
/// first checks volume schema, page CRC, root mapping and dictionary. Recompute
/// corrected values from raw bits, comparing status, padding and all 64 bytes.
pub fn decode<'a>(slot: &Slot, ctx: &Context<'_, 'a>) -> Result<Group<'a>, Error> {
    ctx.check()?;
    if slot[..96] != ctx.header() || slot[160..] != [0; 32] {
        return Err(Error::InvalidSlot);
    }
    let raw = |channel, offset: usize| {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&slot[offset..offset + 8]);
        Input {
            channel,
            raw: Raw::Present(f64::from_le_bytes(bytes)),
        }
    };
    let group = match ctx.channels {
        &[one] => ctx.correct(&[raw(one, 104)]),
        &[one, two] => ctx.correct(&[raw(one, 104), raw(two, 120)]),
        _ => return Err(Error::Context),
    }?;
    if slot[96..160] != group.body {
        return Err(Error::InvalidSlot);
    }
    Ok(group)
}
