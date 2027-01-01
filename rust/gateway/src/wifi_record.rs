//! AFWN v1 follows the BLE selection. Fixed-size canonical record, protected
//! by S1 page CRC and generation selector. Never migrate unknown tails.
use crate::{
    config::Selection,
    media::{Flash, Media},
    network::Station,
    selection_record,
    settings::{self, Active, Error},
};
use atomfast_core::afm::Page;
const START: usize = selection_record::SIZE;
pub const END: usize = START + 104;

pub enum Saved<'a> {
    Empty,
    Pending(Station<'a>),
    Verified(Station<'a>),
}
impl Saved<'_> {
    #[cfg(feature = "f1")]
    pub(crate) fn matches_station(&self, proposed: &Station<'_>) -> bool {
        let (Self::Pending(saved) | Self::Verified(saved)) = self else {
            return false;
        };
        let mut actual = [0; 64];
        let mut next = [0; 64];
        saved.copy_to(&mut [0; 32], &mut actual);
        proposed.copy_to(&mut [0; 32], &mut next);
        saved.ssid() == proposed.ssid()
            && saved.passphrase_len() == proposed.passphrase_len()
            && actual
                .iter()
                .zip(next)
                .fold(0u8, |diff, (a, b)| diff | core::hint::black_box(*a ^ b))
                == 0
    }
    fn encode(&self) -> [u8; 104] {
        let mut dst = [0; 104];
        dst[..5].copy_from_slice(b"AFWN\x01");
        if let Self::Pending(s) | Self::Verified(s) = self {
            dst[5] = if matches!(self, Self::Pending(_)) {
                1
            } else {
                2
            };
            dst[6] = s.ssid().len() as u8;
            dst[7] = s.passphrase_len() as u8;
            let (head, pass) = dst.split_at_mut(40);
            s.copy_to(
                (&mut head[8..]).try_into().unwrap(),
                pass.try_into().unwrap(),
            );
        }
        dst
    }
}
/// For a verified factory payload before the first BLE selection.
pub fn initial() -> [u8; END] {
    let mut bytes = [0; END];
    bytes[START..].copy_from_slice(&Saved::Empty.encode());
    bytes
}
pub fn decode(bytes: &[u8]) -> Option<Saved<'_>> {
    if bytes.len() == START {
        return Some(Saved::Empty);
    }
    let b = bytes.get(START..END)?;
    let saved = match b[5] {
        0 => Saved::Empty,
        1 | 2 => {
            let s = Station::new(
                b[8..40].get(..b[6] as usize)?,
                b[40..].get(..b[7] as usize)?,
            )?;
            if b[5] == 1 {
                Saved::Pending(s)
            } else {
                Saved::Verified(s)
            }
        }
        _ => return None,
    };
    (saved.encode() == b).then_some(saved)
}

#[cfg(all(test, feature = "f1"))]
#[test]
fn f1_wifi_repeated_station_matches_the_whole_pair() {
    let station = || Station::new(b"lab", b"abcdefgh").unwrap();
    for saved in [Saved::Pending(station()), Saved::Verified(station())] {
        assert!(saved.matches_station(&station()));
        assert!(!saved.matches_station(&Station::new(b"other", b"abcdefgh").unwrap()));
        assert!(!saved.matches_station(&Station::new(b"lab", b"abcdefgi").unwrap()));
        assert!(!saved.matches_station(&Station::new(b"lab", b"").unwrap()));
    }
    assert!(!Saved::Empty.matches_station(&station()));
}

pub enum Change<'a> {
    Connect(Station<'a>),
    Reset,
    /// Supply the exact record used to start the SDK, not a new submission.
    Confirm(Station<'a>),
}
pub(crate) fn update<F: Flash>(
    media: &mut Media<F>,
    before: Option<Active>,
    change: Change<'_>,
    buf: &mut [u8],
    page: &mut Page,
) -> Result<Active, Error<F::Error>> {
    if buf.len() < END {
        return Err(Error::Size);
    }
    if settings::load(media, page, Some(buf))? != before {
        return Err(Error::Conflict);
    }
    let (expected, len) = if let Some(old) = before {
        (old.generation, old.len)
    } else {
        if !selection_record::encode(
            buf,
            Selection {
                revision: 0,
                device: None,
            },
            None,
        ) {
            return Err(Error::Invalid);
        }
        (0, START)
    };
    let old = decode(&buf[..len]).ok_or(Error::Invalid)?;
    let record = match change {
        Change::Connect(s) => Saved::Pending(s),
        Change::Reset => Saved::Empty,
        Change::Confirm(s) => {
            let verified = Saved::Verified(s);
            let mut candidate = verified.encode();
            candidate[5] = 1;
            if old.encode() != candidate {
                return Err(Error::Conflict);
            }
            verified
        }
    };
    let encoded = record.encode();
    if let Some(v) = before {
        if old.encode() == encoded {
            return Ok(v);
        }
    }
    buf[START..END].copy_from_slice(&encoded);
    let n = len.max(END);
    let result = settings::commit(media, expected, &buf[..n], page);
    // The selector may be durable even if the write returned an error.
    let after = settings::load(media, page, Some(buf)).map_err(|_| Error::Uncertain)?;
    if after == before {
        return Err(result.err().unwrap_or(Error::Uncertain));
    }
    let active = after.ok_or(Error::Uncertain)?;
    if Some(active.generation) != expected.checked_add(1)
        || active.len != n
        || active.selection
            != before.map_or(
                Selection {
                    revision: 0,
                    device: None,
                },
                |b| b.selection,
            )
        || active.peer != before.and_then(|b| b.peer)
        || buf[START..END] != encoded
    {
        return Err(Error::Uncertain);
    }
    Ok(active)
}
