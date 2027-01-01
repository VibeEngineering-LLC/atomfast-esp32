//! Read-only M1CP §16 observations, in descriptor order. The storage owner
//! must serialize the whole scan with any change to the selected S1 volume.
//! A failed read invalidates the dependent group, including any valid prefix.
use crate::{
    afm_store::{
        batch::Scratch,
        status::{self, State},
        Store,
    },
    catalog,
    media::{Flash, Media},
    pg_config, placement, registration, settings,
    update::{log, Journal},
    volume::{Volume, FORMAT},
};
#[cfg(any(test, target_os = "espidf"))]
use crate::{
    contract_evidence::{Evidence, State as ContractState},
    update_owner::Binding,
    working_image::Inventory,
};
use atomfast_core::afm::{Page, Slot};

/// Independent facts for this W/C pair. Neither modes nor rollback can
/// substitute for server evidence or missing local observations.
#[cfg(any(test, target_os = "espidf"))]
pub struct Checks<'a> {
    pub contracts: Evidence<'a>,
    pub modes: bool,
    pub rollback: bool,
}

/// Versions of internal structures are diagnostic, not M1CP masks.
pub struct Local {
    /// Primary scope from the selected volume and effective descriptor.
    pub installation: atomfast_core::pg::grant::Scope,
    pub identity_revision: u8,
    pub status_revision: u8,
    pub sources: u32,
    pub clocks: usize,
    pub occupied_slots: usize,
    pub attempts: usize,
}
pub struct Report {
    local: Option<Local>,
    journal: Option<Option<Journal>>,
    settings: Option<u32>,
    #[cfg(test)]
    fixture: Option<[Option<u32>; 12]>,
}

impl Report {
    pub fn local(&self) -> Option<&Local> {
        self.local.as_ref()
    }
    pub fn journal(&self) -> Option<Journal> {
        self.journal.flatten()
    }
    /// None is unknown. Some(0) requires a complete, positive empty scan.
    pub fn observed(&self) -> [Option<u32>; 12] {
        #[cfg(test)]
        if let Some(rows) = self.fixture {
            return rows;
        }
        let local = self.local();
        let settings = self.settings;
        let selector = settings;
        let internal = local.map(|_| 1); // AFM1-R1, validated with volume::FORMAT
        let card = None;
        // M1SC and clock entries alone do not cover the full dictionary.
        // In particular neither M1ID v2 nor v3 has a specified M1CP mapping.
        let dictionary = None;
        // The AFM1 slot count is local evidence only. It does not specify
        // the queue format or prove that every other lane is empty.
        let queue = None;
        let attempt = local.map(|v| if v.attempts == 0 { 0 } else { 2 });
        let delivery = local.filter(|v| v.status_revision == 1).map(|_| 1);
        let import = None;
        let update = self.journal.map(|j| u32::from(j.is_some()));
        let database = None;
        let service = None;
        [
            settings, selector, internal, card, dictionary, queue, attempt, delivery, import,
            update, database, service,
        ]
    }
    /// Independent diagnostics in M1CP order. No effect on local operation.
    #[cfg(any(test, target_os = "espidf"))]
    pub fn contracts(&self, current: Binding<'_>, evidence: &Evidence<'_>) -> [ContractState; 2] {
        evidence.inspect(current, self.local().map(|v| v.installation))
    }
    #[cfg(any(test, target_os = "espidf"))]
    pub fn finish(self, current: Binding<'_>, checks: Checks<'_>) -> Option<Inventory> {
        let mut observed = self.observed();
        let [database, service] = self
            .contracts(current, &checks.contracts)
            .map(ContractState::mask);
        observed[10] = database;
        observed[11] = service;
        if !checks.modes
            || !checks.rollback
            || !observed.iter().all(|m| matches!(m, Some(0..=3)))
            || !observed[9..].iter().all(|m| matches!(m, Some(1..=3)))
        {
            return None;
        }
        Some(Inventory {
            observed,
            database: database.is_some(),
            service: service.is_some(),
            modes: checks.modes,
            rollback: checks.rollback,
        })
    }
    #[cfg(test)]
    pub(crate) fn fixture(rows: [Option<u32>; 12]) -> Self {
        Self {
            local: None,
            journal: None,
            settings: None,
            fixture: Some(rows),
        }
    }
}

/// Use the same physical source for S1 media and the three journal sectors.
/// The caller supplies the factory board identity and reusable scratch space.
/// No cold-start recovery, provisioning, network requests or flash writes.
pub fn scan<F: Flash>(
    media: &mut Media<F>,
    board: [u8; 6],
    pages: &impl log::Pages,
    work: Scratch<'_>,
) -> Report {
    let settings = read_settings(media, work.page);
    let journal = log::scan(pages);
    let local = read_local(media, board, work);
    Report {
        local,
        journal,
        settings,
        #[cfg(test)]
        fixture: None,
    }
}
fn read_settings<F: Flash>(media: &mut Media<F>, page: &mut Page) -> Option<u32> {
    settings::inspect(media, page, &mut [0; pg_config::END], pg_config::stored).map(u32::from)
}
fn read_local<F: Flash>(media: &mut Media<F>, board: [u8; 6], work: Scratch<'_>) -> Option<Local> {
    let Scratch {
        page: p,
        descriptor: d,
        pair,
        patches,
    } = work;
    let volume = Volume::load(media, p).ok()?;
    if volume.board != board {
        return None;
    }
    let mut store = Store::mount(media, FORMAT, volume.instance, p, |root| {
        volume.effective(root).is_some()
    })
    .ok()?;
    if !store.settled() {
        return None;
    }
    let head = registration::check_lineage(&mut store, d, p).ok()?;
    let binding = volume.effective(d)?;
    let status_revision = d[4];
    let sources = store.sources(d, p).ok()?;
    let clocks = store.clocks(d, p).ok()?;
    store.check_wall(d, p).ok()?;
    store.check_losses(d, p).ok()?;
    store.check_events(d, &mut pair[0], p).ok()?;
    store.check_measures(d, &mut pair[0], p).ok()?;
    crate::afm_store::ingress_log::Diagnostics::read(d, volume.instance)?;
    let mut queued = 0;
    let mut sending = 0;
    let [map, aux] = pair;
    for start in (0..placement::PAGES).step_by(status::GROUP) {
        store
            .placement_group(binding, start / status::GROUP, d, map)
            .ok()?;
        for id in start..(start + status::GROUP).min(placement::PAGES) {
            let rows = placement::rows(&mut store, id, map, p).ok()?;
            for (i, row) in rows.iter().enumerate() {
                let Some(row) = row else { continue };
                let offset = 64 + i * 192;
                let slot: &Slot = p[offset..offset + 192].try_into().ok()?;
                if slot[..24] != volume.instance
                    || slot[24] != 1
                    || !registration::covers(d, head, slot)
                {
                    return None;
                }
                let raw = atomfast_core::raw::decode(slot).ok()?;
                let index = raw.meta.dictionary_index;
                let source = match (raw.meta.timestamp, raw.meta.version) {
                    (atomfast_core::raw::Timestamp::Derived(_), 2) => {
                        store.active_clock(index, aux).ok()?.derived_source(&raw)?
                    }
                    (atomfast_core::raw::Timestamp::Derived(_), _) => return None,
                    (_, 1) => index,
                    _ => return None,
                };
                if !sources.accepts(slot, source) || (raw.meta.valid && raw.sample().is_none()) {
                    return None;
                }
                queued += 1;
                sending += usize::from(row.state == State::Sending);
            }
        }
    }
    let mut attempts = 0;
    let mut held = 0;
    let mut first = [0; atomfast_core::exchange::MAX_ROWS];
    for worker in 0..2 {
        let start = status::SIZE + 24 * usize::from(worker);
        if d[start..start + 24] == [0; 24] {
            continue;
        }
        let count = store
            .inspect_batch(binding, worker, pair, d, p, patches, true)
            .ok()?;
        for (i, patch) in patches[..count].iter().enumerate() {
            if worker == 0 {
                first[i] = patch.slot
            } else if first[..held].contains(&patch.slot) {
                return None;
            }
        }
        held += count;
        attempts += 1;
    }
    if held != sending || store.active_descriptor(p).ok()? != d {
        return None;
    }
    Some(Local {
        installation: atomfast_core::pg::grant::Scope {
            worker: 0,
            instance: volume.instance,
            target: binding.target,
            generation: binding.database_generation,
            revision: binding.revision,
        },
        identity_revision: if volume.accounting_area.is_some() {
            3
        } else {
            2
        },
        status_revision,
        sources: catalog::source_count(d),
        clocks,
        occupied_slots: queued,
        attempts,
    })
}
#[cfg(test)]
#[path = "inventory_tests.rs"]
pub(crate) mod tests;
