//! M1SC kind 3, shared indices 1..=64. Header and raw rows are unchanged.
//! A row stores the fixed M1 channel layout and the original poll binding.
//! No correction set or time evidence is implied by this kind.
use super::*;
use crate::poll::{record::Context, Binding, Sensor};
use atomfast_core::{
    channel::{Channel::*, Source as Stream},
    raw::Timestamp,
};
use core::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Environment {
    pub binding: Binding,
    pub stream: u32,
    pub humidity_first: bool,
    pub revision: u64,
    pub config_revision: u64,
    pub dictionary_revision: u64,
}
impl Environment {
    fn valid(self) -> bool {
        self.stream > 1
            && self.stream != super::super::events::STREAM
            && self.dictionary_revision != crate::manifest::EVENT_DICTIONARY
            && self.revision != 0
            && self.config_revision != 0
            && self.dictionary_revision != 0
            && self.binding.identity != 0
            && (!self.humidity_first
                || matches!(
                    self.binding.sensor,
                    Sensor::IndoorSht45 | Sensor::OutdoorSht45
                ))
    }
    pub(super) fn compatible(self, other: Self) -> bool {
        let same = self.stream == other.stream;
        same == (self.binding.sensor == other.binding.sensor
            && self.binding.identity == other.binding.identity)
            && (!same
                || (self.config_revision != other.config_revision
                    && self.humidity_first == other.humidity_first))
    }
    fn encode(self, r: &mut [u8]) {
        r[4] = 3;
        r[5] = match self.binding.sensor {
            Sensor::IndoorSht45 => 1,
            Sensor::OutdoorSht45 => 2,
            Sensor::Scd43 => 3,
            Sensor::Bmp580 => 4,
        };
        r[6] = u8::from(self.humidity_first);
        r[8..16].copy_from_slice(&self.binding.identity.to_le_bytes());
        r[16..20].copy_from_slice(&self.stream.to_le_bytes());
        r[20..24].copy_from_slice(&self.binding.period_us.get().to_le_bytes());
        r[24..32].copy_from_slice(&self.config_revision.to_le_bytes());
        r[32..40].copy_from_slice(&self.dictionary_revision.to_le_bytes());
        r[40..48].copy_from_slice(&self.revision.to_le_bytes());
    }
    pub(super) fn read(p: &Page, i: usize) -> Option<Self> {
        let k = 128 + i * WIDTH;
        let r = &p[k..k + WIDTH];
        if r[4] != 3 || r[6] > 1 || r[7] != 0 {
            return None;
        }
        let sensor = match r[5] {
            1 => Sensor::IndoorSht45,
            2 => Sensor::OutdoorSht45,
            3 => Sensor::Scd43,
            4 => Sensor::Bmp580,
            _ => return None,
        };
        let value = Self {
            binding: Binding {
                sensor,
                identity: wide(r, 8),
                period_us: NonZeroU32::new(u32::from_le_bytes(r[20..24].try_into().ok()?))?,
            },
            stream: u32::from_le_bytes(r[16..20].try_into().ok()?),
            humidity_first: r[6] == 1,
            config_revision: wide(r, 24),
            dictionary_revision: wide(r, 32),
            revision: wide(r, 40),
        };
        value.valid().then_some(value)
    }
    pub(crate) fn context(self, instance: [u8; 24], index: u32) -> Context<'static, 'static> {
        Context {
            binding: self.binding,
            revision: self.revision,
            source: Stream {
                instance,
                stream: self.stream,
            },
            channels: match self.binding.sensor {
                Sensor::Scd43 => &[Co2],
                Sensor::Bmp580 => &[Pressure],
                _ if self.humidity_first => &[Humidity, Temperature],
                _ => &[Temperature, Humidity],
            },
            dictionary_index: index,
            config_revision: self.config_revision,
            seq: 0,
            registration_order: 0,
            boot: 0,
            read_us: 0,
            timestamp: Timestamp::Unknown,
            correction_revision: 0,
            corrections: None,
        }
    }
}

/// Borrow the caller's validated page, never another table on the stack.
pub struct Dictionary<'a> {
    page: &'a Page,
    instance: [u8; 24],
    link: [u8; 24],
}
impl Dictionary<'_> {
    pub fn matches(&self, d: &Descriptor) -> bool {
        d[BASE..END] == self.link && registration::read(d, self.instance).is_some()
    }
    pub(crate) fn get(&self, index: u32) -> Option<Environment> {
        if !(1..=u32::from(self.link[6])).contains(&index) {
            return None;
        }
        Environment::read(self.page, index as usize - 1)
    }
    /// The caller binds the sample's own counters and monotonic timestamp.
    pub fn resolve(&self, index: u32) -> Option<Context<'static, 'static>> {
        Some(self.get(index)?.context(self.instance, index))
    }
    pub fn dictionary_revision(&self, index: u32) -> Option<u64> {
        Some(self.get(index)?.dictionary_revision)
    }
}
impl<F: Flash> Store<'_, F> {
    pub fn environment_dictionary<'a>(
        &mut self,
        d: &mut Descriptor,
        p: &'a mut Page,
    ) -> Result<Dictionary<'a>, Error<F::Error>> {
        if self.uncertain() {
            return Err(Error::Uncertain);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        let instance = self.instance();
        registration::read(d, instance).ok_or(Error::Dependencies)?;
        self.source_page(d, p, false)?;
        Ok(Dictionary {
            page: p,
            instance,
            link: d[BASE..END].try_into().unwrap(),
        })
    }
    pub fn resolve_environment(
        &mut self,
        index: u32,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<Context<'static, 'static>, Error<F::Error>> {
        self.environment_dictionary(d, p)?
            .resolve(index)
            .ok_or(Error::Dependencies)
    }
    /// Register before starting the placement directory. A newly published
    /// dictionary invalidates earlier generation-bound reservations.
    pub fn save_environment(
        &mut self,
        expected: u64,
        e: Environment,
        d: &mut Descriptor,
        p: &mut Page,
    ) -> Result<u32, Error<F::Error>> {
        if !self.settled() || expected != self.generation() {
            return Err(Error::Conflict);
        }
        if !e.valid() || registration::is_raw_stream(e.stream) {
            return Err(Error::Dependencies);
        }
        d.copy_from_slice(self.active_descriptor(p)?);
        self.check_clock_revision(d, e.dictionary_revision, p)?;
        let n = self.source_page(d, p, false)?;
        for i in 0..n {
            if let Some(existing) = Environment::read(p, i) {
                if e == existing {
                    return Ok((i + 1) as u32);
                }
                if !e.compatible(existing) {
                    return Err(Error::Conflict);
                }
            }
            if revision(p, i) == e.dictionary_revision {
                return Err(Error::Conflict);
            }
        }
        if n == MAX {
            return Err(Error::Exhausted);
        }
        let index = (n + 1) as u32;
        let k = 128 + n * WIDTH;
        e.encode(&mut p[k..k + WIDTH]);
        self.stage_row(n, d, p)?;
        self.source_page(d, p, true)?;
        if Environment::read(p, n) != Some(e) {
            return Err(Error::Dependencies);
        }
        self.publish_status(d, p)?;
        if self.active_descriptor(p)? != d
            || self.environment_dictionary(d, p)?.get(index) != Some(e)
        {
            return Err(Error::Dependencies);
        }
        Ok(index)
    }
}
