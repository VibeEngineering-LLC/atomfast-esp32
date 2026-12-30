//! Environmental readings (08 §24). Resolve immutable dictionary objects before
//! committing a group. All comparisons include signed zeros and decimal spelling.
use core::fmt::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    pub instance: [u8; 24],
    pub stream: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Temperature,
    Humidity,
    Pressure,
    Co2,
}

impl Channel {
    pub const fn unit(self) -> &'static str {
        match self {
            Self::Temperature => "degC",
            Self::Humidity => "pctRH",
            Self::Pressure => "Pa",
            Self::Co2 => "ppm",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    pub id: u64,
    pub revision: u64,
}

/// Only the add operation is supported. Reject other operations at decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Add<'a> {
    pub source: Source,
    pub channel: Channel,
    pub unit: &'a str,
    pub key: Reference,
    pub effective_seq: u64,
    pub decimal: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct Member<'a> {
    pub channel: Channel,
    /// None encodes (null, 0). A nonzero reference needs a resolved object.
    pub reference: Option<Reference>,
    pub resolved: Option<Add<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Set<'s, 'a> {
    pub source: Source,
    pub revision: u64,
    pub members: &'s [Member<'a>],
}

#[derive(Clone, Copy, Debug)]
pub enum Raw {
    Present(f64),
    Missing,
    Error,
}

#[derive(Clone, Copy, Debug)]
pub struct Input {
    pub channel: Channel,
    pub raw: Raw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Pending,
    Conflict,
    InvalidDecimal,
    NonFinite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group<'a> {
    pub source: Source,
    pub seq: u64,
    pub channels: [Option<Channel>; 3],
    pub corrections: [Option<Add<'a>>; 3],
    pub body: [u8; 64],
}

impl Group<'_> {
    /// Compare with an existing registration, including on a time-only revision.
    /// A successful replay must not allocate another registration.
    pub fn verify_replay(&self, incoming: &Group<'_>) -> Result<(), Error> {
        if self == incoming {
            Ok(())
        } else {
            Err(Error::Conflict)
        }
    }
}

fn resolve<'a>(
    member: Member<'a>,
    source: Source,
    channel: Channel,
    seq: u64,
) -> Result<Option<Add<'a>>, Error> {
    if member.channel != channel {
        return Err(Error::Conflict);
    }
    match (member.reference, member.resolved) {
        (None, None) => Ok(None),
        (Some(key), _) if key.revision == 0 => Err(Error::Conflict),
        (Some(_), None) => Err(Error::Pending),
        (Some(key), Some(add))
            if add.key == key
                && add.source == source
                && add.channel == channel
                && add.unit == channel.unit()
                && add.effective_seq <= seq =>
        {
            Ok(Some(add))
        }
        _ => Err(Error::Conflict),
    }
}

/// Channels must be in immutable source order. Rows may arrive in any order.
/// The caller retains the original raw inputs for retries.
pub fn correct<'a>(
    source: Source,
    seq: u64,
    channels: &[Channel],
    rows: &[Input],
    revision: u64,
    set: Option<Set<'_, 'a>>,
) -> Result<Group<'a>, Error> {
    if !(1..=3).contains(&channels.len()) || rows.len() != channels.len() {
        return Err(Error::Conflict);
    }
    match (revision, set) {
        (0, None) => {}
        (0, Some(_)) => return Err(Error::Conflict),
        (_, None) => return Err(Error::Pending),
        (_, Some(s))
            if s.source != source
                || s.revision != revision
                || s.members.len() != channels.len() =>
        {
            return Err(Error::Conflict)
        }
        _ => {}
    }
    let mut group = Group {
        source,
        seq,
        channels: [None; 3],
        corrections: [None; 3],
        body: [0; 64],
    };
    group.body[56..].copy_from_slice(&revision.to_le_bytes());
    for (i, &channel) in channels.iter().enumerate() {
        if channels[..i].contains(&channel) {
            return Err(Error::Conflict);
        }
        let row = rows
            .iter()
            .find(|r| r.channel == channel)
            .ok_or(Error::Conflict)?;
        group.channels[i] = Some(channel);
        let add = match set {
            Some(s) => resolve(s.members[i], source, channel, seq)?,
            None => None,
        };
        group.corrections[i] = add;
        let delta = add
            .map(|a| {
                let value = a
                    .decimal
                    .parse::<f64>()
                    .map_err(|_| Error::InvalidDecimal)?;
                if value.is_finite() {
                    Ok(value)
                } else {
                    Err(Error::NonFinite)
                }
            })
            .transpose()?;
        match row.raw {
            Raw::Missing => group.body[4 + i] = 1,
            Raw::Error => group.body[4 + i] = 2,
            Raw::Present(raw) => {
                if !raw.is_finite() {
                    return Err(Error::NonFinite);
                }
                let value = match delta {
                    Some(d) => raw + d,
                    None => raw,
                };
                if !value.is_finite() {
                    return Err(Error::NonFinite);
                }
                group.body[0] |= 1 << i;
                let start = 8 + 16 * i;
                group.body[start..start + 8].copy_from_slice(&raw.to_le_bytes());
                group.body[start + 8..start + 16].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    Ok(group)
}

// A finite binary64 needs at most 17 significant digits and a 3-digit exponent.
#[derive(Default)]
struct Number {
    bytes: [u8; 24],
    len: usize,
}

impl Write for Number {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

impl Number {
    fn as_str(&self) -> Result<&str, fmt::Error> {
        core::str::from_utf8(&self.bytes[..self.len]).map_err(|_| fmt::Error)
    }
}

/// Write the shorter fixed or scientific form, preferring fixed on a tie.
/// This is for environmental CSV only, without the measurement .0 convention.
pub fn write_csv_number(out: &mut impl Write, value: f64) -> fmt::Result {
    if !value.is_finite() {
        return Err(fmt::Error);
    }
    let mut shortest = Number::default();
    write!(shortest, "{value:e}")?;
    let (mantissa, _) = shortest.as_str()?.split_once('e').ok_or(fmt::Error)?;
    let precision = mantissa.bytes().filter(u8::is_ascii_digit).count() - 1;
    // Rust's shortest formatter can break decimal ties upward. Explicit
    // precision rounds to even. At asymmetric binary intervals keep the
    // shortest candidate if the nearest decimal would not round-trip.
    let mut nearest = Number::default();
    write!(nearest, "{value:.precision$e}")?;
    let number = if nearest
        .as_str()?
        .parse::<f64>()
        .map_err(|_| fmt::Error)?
        .to_bits()
        == value.to_bits()
    {
        nearest.as_str()?
    } else {
        shortest.as_str()?
    };
    let (mantissa, exponent) = number.split_once('e').ok_or(fmt::Error)?;
    let order = exponent.parse::<i32>().map_err(|_| fmt::Error)?;
    let places = precision as i32 - order;
    let width = if order < 0 {
        2 + places
    } else {
        order + 1 + if places > 0 { places + 1 } else { 0 }
    };
    let sign = i32::from(value.is_sign_negative());
    if width + sign > number.len() as i32 {
        return out.write_str(number);
    }
    if value.is_sign_negative() {
        out.write_char('-')?;
    }
    let mut digits = mantissa.chars().filter(char::is_ascii_digit);
    if order < 0 {
        out.write_str("0.")?;
        for _ in order + 1..0 {
            out.write_char('0')?;
        }
    } else {
        for _ in 0..=order {
            out.write_char(digits.next().unwrap_or('0'))?;
        }
        if places > 0 {
            out.write_char('.')?;
        }
    }
    for digit in digits {
        out.write_char(digit)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Channel::{Humidity, Pressure, Temperature};

    const SOURCE: Source = Source {
        instance: [1; 24],
        stream: 5,
    };
    const KEY: Reference = Reference {
        id: 11,
        revision: 1,
    };
    const ADD: Add<'static> = Add {
        source: SOURCE,
        channel: Temperature,
        unit: "degC",
        key: KEY,
        effective_seq: 7,
        decimal: "-0.1",
    };
    const TEMP: Member<'static> = Member {
        channel: Temperature,
        reference: Some(KEY),
        resolved: Some(ADD),
    };

    fn one(raw: f64, member: Member<'static>) -> Result<Group<'static>, Error> {
        // The returned group borrows only the decimal and unit strings.
        let members = [member];
        correct(
            SOURCE,
            7,
            &[Temperature],
            &[Input {
                channel: Temperature,
                raw: Raw::Present(raw),
            }],
            1,
            Some(Set {
                source: SOURCE,
                revision: 1,
                members: &members,
            }),
        )
    }

    fn corrected(raw: f64, decimal: &'static str) -> Result<Group<'static>, Error> {
        one(
            raw,
            Member {
                resolved: Some(Add { decimal, ..ADD }),
                ..TEMP
            },
        )
    }

    fn check_csv(value: f64, expected: &str) {
        let mut output = Number::default();
        write_csv_number(&mut output, value).unwrap();
        assert_eq!(output.as_str().unwrap(), expected);
        assert_eq!(expected.parse::<f64>().unwrap().to_bits(), value.to_bits());
    }

    #[test]
    fn decimal_examples_and_replay() {
        for (decimal, bits, text) in [
            ("-0.1", 0x3f99_9999_9999_9998_u64, "0.024999999999999994"),
            ("0.1", 0x3fcc_cccc_cccc_cccd, "0.225"),
        ] {
            let group = corrected(0.125, decimal).unwrap();
            assert_eq!(group.body[8..16], 0.125_f64.to_le_bytes());
            assert_eq!(group.body[16..24], bits.to_le_bytes());
            assert_eq!(group.body[56..], 1_u64.to_le_bytes());
            assert_eq!(group.corrections[0].unwrap().decimal, decimal);
            check_csv(f64::from_bits(bits), text);
            assert_eq!(
                group.verify_replay(&corrected(0.125, decimal).unwrap()),
                Ok(())
            );
            let mut altered = group;
            altered.body[16..24].copy_from_slice(&0.025_f64.to_le_bytes());
            assert_eq!(group.verify_replay(&altered), Err(Error::Conflict));
            let mut changed = group;
            changed.body[56] = 2;
            assert_eq!(group.verify_replay(&changed), Err(Error::Conflict));
        }
        let original = corrected(0.125, "-0.1").unwrap();
        assert_eq!(
            original.verify_replay(&corrected(0.125, "-0.10").unwrap()),
            Err(Error::Conflict)
        );
    }

    #[test]
    fn ordered_group_and_absent_slots() {
        let channels = [Temperature, Humidity, Pressure];
        let empty = |channel| Member {
            channel,
            reference: None,
            resolved: None,
        };
        let members = [
            Member {
                resolved: Some(Add {
                    decimal: "0.10",
                    ..ADD
                }),
                ..TEMP
            },
            empty(Humidity),
            empty(Pressure),
        ];
        let set = Set {
            source: SOURCE,
            revision: 11,
            members: &members,
        };
        for (raw, status) in [(Raw::Missing, 1), (Raw::Error, 2)] {
            let mut rows = [
                Input {
                    channel: Pressure,
                    raw: Raw::Present(101325.0),
                },
                Input {
                    channel: Humidity,
                    raw,
                },
                Input {
                    channel: Temperature,
                    raw: Raw::Present(20.0),
                },
            ];
            let group = correct(SOURCE, 7, &channels, &rows, 11, Some(set)).unwrap();
            assert_eq!(group.body[..8], [5, 0, 0, 0, 0, status, 0, 0]);
            assert_eq!(group.body[16..24], 20.1_f64.to_le_bytes());
            assert_eq!(group.body[24..40], [0; 16]);
            assert_eq!(group.body[48..56], 101325_f64.to_le_bytes());
            assert_eq!(
                correct(SOURCE, 7, &channels, &rows, 12, Some(set)),
                Err(Error::Conflict)
            );
            assert_eq!(
                correct(SOURCE, 7, &channels, &rows, 11, None),
                Err(Error::Pending)
            );
            rows[0] = rows[2];
            assert_eq!(
                correct(SOURCE, 7, &channels, &rows, 11, Some(set)),
                Err(Error::Conflict)
            );
        }
        let absent = [Input {
            channel: Temperature,
            raw: Raw::Missing,
        }];
        let group = correct(
            SOURCE,
            7,
            &channels[..1],
            &absent,
            11,
            Some(Set {
                members: &members[..1],
                ..set
            }),
        )
        .unwrap();
        assert_eq!(group.body[4], 1);
        assert_eq!(group.body[8..56], [0; 48]);
        assert_eq!(group.corrections[0].unwrap().key, KEY);
    }

    #[test]
    fn reject_wrong_or_unresolved_references() {
        assert_eq!(
            one(
                0.0,
                Member {
                    resolved: None,
                    ..TEMP
                }
            ),
            Err(Error::Pending)
        );
        for add in [
            Add {
                source: Source {
                    stream: 6,
                    ..SOURCE
                },
                ..ADD
            },
            Add {
                source: Source {
                    instance: [2; 24],
                    ..SOURCE
                },
                ..ADD
            },
            Add {
                channel: Humidity,
                ..ADD
            },
            Add { unit: "Pa", ..ADD },
            Add {
                key: Reference { id: 12, ..KEY },
                ..ADD
            },
            Add {
                key: Reference { revision: 2, ..KEY },
                ..ADD
            },
            Add {
                effective_seq: 8,
                ..ADD
            },
        ] {
            assert_eq!(
                one(
                    0.0,
                    Member {
                        resolved: Some(add),
                        ..TEMP
                    }
                ),
                Err(Error::Conflict)
            );
        }
        assert_eq!(corrected(0.0, "0,10"), Err(Error::InvalidDecimal));
        for (raw, text) in [
            (f64::NAN, "0"),
            (f64::INFINITY, "0"),
            (1.0, "NaN"),
            (1.0, "1e400"),
            (f64::MAX, "1e308"),
        ] {
            assert_eq!(corrected(raw, text), Err(Error::NonFinite));
        }
    }

    #[test]
    fn signed_zero_subnormals_and_ties() {
        let group = correct(
            SOURCE,
            7,
            &[Temperature],
            &[Input {
                channel: Temperature,
                raw: Raw::Present(-0.0),
            }],
            0,
            None,
        )
        .unwrap();
        assert_eq!(group.body[16..24], (-0.0_f64).to_le_bytes());
        assert_eq!(group.body[24..], [0; 40]);
        for (raw, text, expected) in [
            (-0.0, "0", 0.0_f64),
            (-0.0, "-0", -0.0),
            (f64::from_bits(1), "5e-324", f64::from_bits(2)),
            (1.0, "1.1102230246251565404236316680908203125e-16", 1.0),
            (
                0.0,
                "1.00000000000000011102230246251565404236316680908203125",
                1.0,
            ),
        ] {
            assert_eq!(
                corrected(raw, text).unwrap().body[16..24],
                expected.to_le_bytes()
            );
        }
        check_csv(-0.0, "-0");
        check_csv(20.0, "20");
        check_csv(101325.0, "101325");
        check_csv(f64::from_bits(1), "5e-324");
        check_csv(f64::MAX, "1.7976931348623157e308");
        check_csv(1_000_000_000_000_000.25, "1000000000000000.2");
        assert!(write_csv_number(&mut Number::default(), f64::NAN).is_err());
    }
}
