//! Read-only S1 preflight. Success does not authorize provisioning.
//! The owner must exclude concurrent writers through the provision decision.
use crate::{
    afm_store::Error,
    media::{Bank, Flash, Media, Region, PAGE},
};
use atomfast_core::afm::Page;

/// Inspect every byte exposed by Media, including inactive banks and reserves.
/// Stop on the first non-erased byte or read failure. Never infer emptiness
/// from an absent root or from an all-zero image.
pub fn ensure_blank<F: Flash>(media: &mut Media<F>, p: &mut Page) -> Result<(), Error<F::Error>> {
    inspect(media, p, false)
}

pub(crate) fn outside_identity<F: Flash>(
    media: &mut Media<F>,
    p: &mut Page,
) -> Result<(), Error<F::Error>> {
    inspect(media, p, true)
}
fn inspect<F: Flash>(
    media: &mut Media<F>,
    p: &mut Page,
    resume: bool,
) -> Result<(), Error<F::Error>> {
    use Region::*;
    for region in [
        Config(Bank::A),
        Config(Bank::B),
        Selector,
        Spare,
        EmergencyData(Bank::A),
        Transaction(Bank::A),
        EmergencyDescriptor(Bank::A),
        EmergencyData(Bank::B),
        Transaction(Bank::B),
        EmergencyDescriptor(Bank::B),
        Measurements,
        MeasurementStatus,
        MeasurementIndex,
        MeasurementSpare,
        Events,
        EventStatus,
        EventSpare,
        Afm1,
        Protected,
    ] {
        for offset in (0..region.bytes()).step_by(PAGE) {
            if resume
                && region == Protected
                && crate::volume::COPIES.contains(&(offset / PAGE as u32))
            {
                continue;
            }
            media.read(region, offset, p)?;
            if p.iter().any(|&b| b != 0xff) {
                return Err(Error::Conflict);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{self, Partition};

    #[derive(Default)]
    struct Mock {
        reads: usize,
        zeroed: bool,
        dirty_last_byte: bool,
        fail_at: Option<usize>,
    }

    impl Flash for &mut Mock {
        type Error = usize;

        fn check_s1(&mut self, _: u32, _: Partition) -> Result<(), usize> {
            Ok(())
        }

        fn read(&mut self, part: Partition, offset: u32, dst: &mut [u8]) -> Result<(), usize> {
            // Independently check physical S1 coverage, skipping SDK and image areas.
            let expected = match self.reads {
                0..=15 => 19 + self.reads,
                16..=41 => 38 + self.reads - 16,
                _ => 2624 + self.reads - 42,
            };
            assert_eq!((part.base + offset) as usize, expected * PAGE);
            assert_eq!(dst.len(), PAGE);
            self.reads += 1;
            if self.fail_at == Some(expected) {
                return Err(expected);
            }
            dst.fill(if self.zeroed { 0 } else { 0xff });
            if self.dirty_last_byte && expected == 8191 {
                dst[PAGE - 1] = 0xfe;
            }
            Ok(())
        }

        fn erase_sector(&mut self, _: Partition, _: u32) -> Result<(), usize> {
            panic!("blank check attempted erase")
        }

        fn program(&mut self, _: Partition, _: u32, _: &[u8]) -> Result<(), usize> {
            panic!("blank check attempted program")
        }
    }

    fn check(mock: &mut Mock) -> Result<(), Error<usize>> {
        let mut media = Media::new(mock).unwrap();
        ensure_blank(&mut media, &mut [0; PAGE])
    }

    #[test]
    fn erased_image_requires_full_coverage() {
        let mut mock = Mock::default();
        assert_eq!(check(&mut mock), Ok(()));
        assert_eq!(mock.reads, 16 + 26 + (8192 - 2624));
    }

    #[test]
    fn all_zero_is_not_erased() {
        let mut mock = Mock {
            zeroed: true,
            ..Mock::default()
        };
        assert_eq!(check(&mut mock), Err(Error::Conflict));
        assert_eq!(mock.reads, 1);
    }

    #[test]
    fn last_bit_of_protected_reserve_prevents_provisioning() {
        let mut mock = Mock {
            dirty_last_byte: true,
            ..Mock::default()
        };
        assert_eq!(check(&mut mock), Err(Error::Conflict));
        assert_eq!(mock.reads, 16 + 26 + (8192 - 2624));
    }

    #[test]
    fn failed_read_in_second_emergency_bank_preserves_io_error() {
        let mut mock = Mock {
            fail_at: Some(63),
            ..Mock::default()
        };
        assert_eq!(check(&mut mock), Err(Error::Media(media::Error::Io(63))));
        assert_eq!(mock.reads, 42);
    }
}
