//! Portable F1 admission. Read-only until the exclusive owner consumes the decision.
#![forbid(unsafe_code)]
#[path = "wifi_import.rs"]
pub(crate) mod wifi_import;
use crate::{
    afm_store::{batch, status, Descriptor, Store},
    blank, identity_page, registration,
    media::{Flash, Media, Region, PAGE},
    volume::{Volume, COPIES, FORMAT},
};
use atomfast_core::afm::Page;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    Fresh,
    Resume(Volume),
    Installed(Volume, u64, u64),
}

pub(crate) fn inspect<F: Flash>(
    media: &mut Media<F>, board: [u8; 6], pages: &mut [Page; 2], d: &mut Descriptor,
) -> Option<State> {
    let [p, other] = pages;
    let mut ids = [None; 2];
    for (bank, sector) in COPIES.into_iter().enumerate() {
        media.read(Region::Protected, sector * PAGE as u32, p).ok()?;
        if !p.iter().all(|&b| b == 255) {
            ids[bank] = Some(identity_page::decode(bank as u8, p)?);
        }
    }
    let [Some(v), second] = ids else {
        blank::ensure_blank(media, p).ok()?;
        return Some(State::Fresh);
    };
    if v.board != board || v.binding.target != [0; 24]
        || v.binding.database_generation != 0 || v.binding.revision != 1
        || v.accounting_area.is_none() || second.is_some_and(|other| other != v)
    {
        return None;
    }
    // Both physical root banks must be erased. Never infer this from a failed mount.
    let mut erased = true;
    for bank in [2, 3] {
        media.read(Region::Protected, bank * PAGE as u32, p).ok()?;
        erased &= p.iter().all(|&b| b == 255);
    }
    if erased {
        blank::outside_identity(media, p).ok()?;
        return Some(State::Resume(v));
    }
    if second? != v || Volume::load(media, p).ok()? != v {
        return None;
    }
    let (generation, boot) = {
        let mut store = Store::mount(media, FORMAT, v.instance, p, |root| {
            root[4] == 1 && v.effective(root).is_some()
                && root[status::SIZE..batch::END].iter().all(|&b| b == 0)
        }).ok()?;
        let head = registration::boot_lineage(&mut store, d, p, other).ok()?.head;
        (store.generation(), head.boot)
    };
    if boot == 0 {
        if generation != 1 { return None; }
        crate::f1_baseline::verify(media, v, pages)?;
    }
    Some(State::Installed(v, generation, boot))
}

#[cfg(test)]
mod tests {
    use super::*;
    mod flash {
        extern crate std;
        use crate as atomfast_gateway;
        include!("../tests/support/flash.rs");
    }
    use flash::Chip;
    const V: Volume = Volume {
        board: [3; 6],
        instance: [4; 24],
        accounting_area: Some([5; 24]),
        binding: status::Binding {
            medium: [6; 16],
            target: [0; 24],
            database_generation: 0,
            revision: 1,
        },
    };
    fn decision(c: &mut Chip) -> Option<State> {
        let n = c.n;
        let result = inspect(&mut Media::new(&mut *c).unwrap(), V.board, &mut [[0; PAGE]; 2], &mut [0; PAGE - 64]);
        assert_eq!(c.n, n);
        result
    }
    fn stage(c: &mut Chip, at: u32, p: &Page) {
        Media::new(c).unwrap().stage(Region::Protected, at, p).unwrap()
    }
    fn identity(c: &mut Chip, bank: usize, volume: Volume) {
        let mut p = [0; PAGE];
        assert!(identity_page::encode(volume, bank as u8, &mut p));
        stage(c, COPIES[bank], &p);
    }
    #[test]
    fn autonomous_blank_and_restored_initial_volume() {
        let mut c = Chip::default();
        assert!(decision(&mut c) == Some(State::Fresh));
        V.prepare(&mut Media::new(&mut c).unwrap(), &mut [0; PAGE - 64], &mut [0; PAGE]).unwrap();
        assert!(decision(&mut c) == Some(State::Installed(V, 1, 0)));
        stage(&mut c, 3, &[0; PAGE]);
        assert!(decision(&mut c).is_none());
    }
    #[test]
    fn emergency_restore_preserves_only_identical_verified_copies() {
        for count in 1..=2 {
            let mut c = Chip::default();
            for bank in 0..count { identity(&mut c, bank, V); }
            assert!(decision(&mut c) == Some(State::Resume(V)));
            let mut dirty = c.clone();
            stage(&mut dirty, 25, &[0; PAGE]);
            assert!(decision(&mut dirty).is_none());
            let v = Volume::resume_install(&mut Media::new(&mut c).unwrap(), V.board,
                &mut [0; PAGE - 64], &mut [0; PAGE]).unwrap();
            assert!(v == V && decision(&mut c) == Some(State::Installed(V, 1, 0)));
        }
    }
    #[test]
    fn damaged_foreign_or_missing_identity_never_authorizes_install() {
        let mut c = Chip::default();
        stage(&mut c, 5, &[0; PAGE]);
        assert!(decision(&mut c).is_none());
        let mut c = Chip::default();
        identity(&mut c, 1, V);
        assert!(decision(&mut c).is_none());
        identity(&mut c, 0, Volume {board:[8;6], ..V});
        assert!(decision(&mut c).is_none());
        identity(&mut c, 0, Volume {instance:[9;24], ..V});
        assert!(decision(&mut c).is_none());
        stage(&mut c, COPIES[0], &[0; PAGE]);
        assert!(decision(&mut c).is_none());
        let mut c = Chip::default();
        identity(&mut c, 0, V);
        identity(&mut c, 1, V);
        stage(&mut c, 2, &[0; PAGE]);
        assert!(decision(&mut c).is_none());
    }
    #[test]
    fn rc8_missing_previous_after_erase() {
        let mut chip = Chip::default();
        V.prepare(&mut Media::new(&mut chip).unwrap(), &mut [0; PAGE - 64], &mut [0; PAGE]).unwrap();
        let mut p=[0; PAGE];
        for g in 1..=2 {
            let mut media=Media::new(&mut chip).unwrap();
            let mut store=Store::mount(&mut media, FORMAT, V.instance, &mut p, |_| true).unwrap();
            registration::Boot::begin(&mut store,g,&mut [0; PAGE-64],&mut p).unwrap();
        }
        assert!(decision(&mut chip)==Some(State::Installed(V,3,2)));
        let next=0xbc0000+(4665+3)*4096;
        let previous=chip.pages.remove(&next).unwrap();
        assert!(decision(&mut chip).is_none());
        {
            let mut media=Media::new(&mut chip).unwrap();
            let mut store=Store::mount(&mut media,FORMAT,V.instance,&mut p,|_|true).unwrap();
            assert_eq!(store.generation(),3);
            assert!(matches!(registration::check_lineage(&mut store,&mut [0;PAGE-64],&mut p),Err(crate::afm_store::Error::Uncertain)));
        }
        chip.pages.insert(next,previous);
        assert!(decision(&mut chip)==Some(State::Installed(V,3,2)));
    }
}
