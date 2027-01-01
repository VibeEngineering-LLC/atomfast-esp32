//! Streaming F1B1 projection for a pristine F02 installation only.
use crate::stream_hash::StreamHash;
use crate::{
    identity_page::encode,
    media::{Bank, Flash, Media, Region, PAGE},
    volume::Volume,
};
use atomfast_core::afm::Page;

#[cfg(feature = "f1")]
#[path = "f1_registered.rs"]
pub mod registered;
const COUNT: u32 = 5610;
type Hash = [u8; 32];

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Digests {
    pub media: Hash,
    pub projection: Hash,
    pub banks: [Hash; 2],
}

/// Physical S1 order, excluding SDK, journal and application areas.
pub fn sectors() -> impl Iterator<Item = (u32, Region, u32)> {
    use Region::*;
    [
        (19, Config(Bank::A)),
        (26, Config(Bank::B)),
        (33, Selector),
        (38, Spare),
        (40, EmergencyData(Bank::A)),
        (50, Transaction(Bank::A)),
        (51, EmergencyDescriptor(Bank::A)),
        (52, EmergencyData(Bank::B)),
        (62, Transaction(Bank::B)),
        (63, EmergencyDescriptor(Bank::B)),
        (2624, Measurements),
        (2872, MeasurementStatus),
        (2876, MeasurementIndex),
        (2878, MeasurementSpare),
        (2880, Events),
        (3002, EventStatus),
        (3006, EventSpare),
        (3008, Afm1),
        (7673, Protected),
    ]
    .into_iter()
    .flat_map(|(base, region)| {
        (0..region.bytes())
            .step_by(PAGE)
            .map(move |off| (base + off / PAGE as u32, region, off))
    })
}

fn block(id: u32) -> [u8; 64] {
    let mut b = [0; 64];
    b[..4].copy_from_slice(&id.to_le_bytes());
    b[4] = match id {
        19..=34 => 4,
        38..=63 | 2878..=2879 | 3006..=3007 | 7673..=7674 => 3,
        7675 | 7743 | 7775 => {
            b[8] = 1;
            1
        }
        _ => 0,
    };
    b[5] = 1;
    b[6] = match id {
        19..=25 | 33 | 40..=51 | 7675 | 7743 => 1,
        26..=32 | 34 | 52..=63 | 7676 | 7775 => 2,
        _ => 0,
    };
    b
}

fn verify_edges<F: Flash>(
    media: &mut Media<F>,
    v: Volume,
    p: &mut Page,
    q: &mut Page,
) -> Option<()> {
    if Volume::load(media, p).ok()? != v {
        return None;
    }
    v.verify_initial(media, q, p).ok()
}

/// Empty V only. A sink must discard the entire partial stream on failure.
/// The caller owns the quiescent medium and independently verifies A/W,
/// board identity, inspection authority and the protected installation plan.
fn pass<F: Flash>(
    media: &mut Media<F>,
    v: Volume,
    [p, q]: &mut [Page; 2],
    mut emit: impl FnMut(&[u8]) -> bool,
) -> Option<Digests> {
    if v.binding.target != [0; 24]
        || v.binding.database_generation != 0
        || v.binding.revision != 1
        || v.accounting_area.is_none()
    {
        return None;
    }
    verify_edges(media, v, p, q)?;
    let mut raw = StreamHash::new()?;
    let mut projection = StreamHash::new()?;
    let mut send = |data: &[u8]| {
        projection.push(data)?;
        emit(data).then_some(())
    };
    let mut header = [0; 128];
    header[..4].copy_from_slice(b"F1B1");
    header[4..8].copy_from_slice(&COUNT.to_le_bytes());
    header[8..32].copy_from_slice(&v.instance);
    header[32] = 1;
    send(&header)?;
    let mut banks = [[0; 32]; 2];
    let mut count = 0;
    // q contains the freshly encoded initial root from verify_edges. It
    // remains untouched until after that root has been compared in-stream.
    for (id, r, off) in sectors() {
        media.read(r, off, p).ok()?;
        raw.push(&p[..])?;
        match id {
            7675 => {
                if p != q {
                    return None;
                }
            }
            7743 | 7775 => {
                let bank = usize::from(id == 7775);
                if !encode(v, bank as u8, q) || p != q {
                    return None;
                }
                let mut identity = StreamHash::new()?;
                identity.push(&p[..])?;
                banks[bank] = identity.finish()?;
                // Do not export the board identifier or its covering CRC.
                p[185..191].fill(0);
                p[60..64].fill(0);
            }
            _ => {
                if p.iter().any(|&x| x != 255) {
                    return None;
                }
                p.fill(0);
            }
        }
        send(&block(id))?;
        send(p)?;
        count += 1;
    }
    if count != COUNT {
        return None;
    }
    verify_edges(media, v, p, q)?;
    Some(Digests {
        media: raw.finish()?,
        projection: projection.finish()?,
        banks,
    })
}

/// Recompute the expected projection inside W, with no outgoing data.
pub fn verify<F: Flash>(media: &mut Media<F>, v: Volume, pages: &mut [Page; 2]) -> Option<Digests> {
    pass(media, v, pages, |_| true)
}

/// Two independent RAM reader passes. The PC must additionally compare the
/// complete saved streams byte-for-byte after durable readback.
pub fn inspect<F: Flash>(
    media: &mut Media<F>,
    v: Volume,
    pages: &mut [Page; 2],
    mut emit: impl FnMut(u8, &[u8]) -> bool,
) -> Option<Digests> {
    let first = pass(media, v, pages, |bytes| emit(0, bytes))?;
    let second = pass(media, v, pages, |bytes| emit(1, bytes))?;
    (first == second).then_some(first)
}
