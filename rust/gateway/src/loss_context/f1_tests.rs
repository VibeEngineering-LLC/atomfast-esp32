#[test]
fn f1_projection_and_distinct_repeated_loss() {
    use sha2::{Digest, Sha256};
    let mut chip = Chip::default();
    let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
    let mut out = [0xff; 2944];
    let mut contexts = [0xff; 1184];
    {
        let mut media = Media::new(&mut chip).unwrap();
        crate::volume::Volume {
            instance: ID,
            board: [2; 6],
            accounting_area: Some([7; 24]),
            binding: Binding {
                medium: [3; 16],
                ..B
            },
        }
        .prepare(&mut media, &mut d, &mut p)
        .unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        assert_eq!(
            s.f1_loss_snapshot(&mut d, &mut p, &mut contexts).unwrap(),
            [0; 24]
        );
        assert_eq!(contexts, [0; 1184]);
        assert_eq!(
            s.f1_loss_projection(&mut d, &mut p, &mut out).unwrap(),
            None
        );
        assert_eq!(out, [0; 2944]);
    }
    for (i, (seq, code, shared, high, count)) in [
        (41, 3, None, 3, 1),
        (42, 4, None, 12, 2),
        (43, 4, Some((1, 12)), 12, 2),
        (42, 4, None, 20, 3),
    ]
    .into_iter()
    .enumerate()
    {
        {
            let mut media = Media::new(&mut chip).unwrap();
            let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
            d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
            s.account_stream(
                1,
                code,
                shared,
                false,
                0,
                None,
                seq,
                1,
                seq * 10,
                seq,
                1,
                &mut d,
                &mut p,
            )
            .unwrap();
            s.publish_status(&d, &mut p).unwrap();
        }
        let mut media = Media::new(&mut chip).unwrap();
        let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
        let t = s.losses(&mut d, &mut p).unwrap();
        assert_eq!((t.lost, t.count(), t.last_id), (i as u64 + 1, count, high));
        let header = s.f1_loss_snapshot(&mut d, &mut p, &mut contexts).unwrap();
        assert_eq!(&header[..8], b"F1ER\x01\0\0\0");
        assert_eq!(
            (wide(&header, 8), wide(&header, 16), wide(&contexts, 8)),
            (count as u64, high, high)
        );
        let hash = s
            .f1_loss_projection(&mut d, &mut p, &mut out)
            .unwrap()
            .unwrap();
        assert_eq!(hash[..], Sha256::digest(out)[..]);
        assert_eq!(&out[..8], b"F1L1\x01\0\0\0");
        assert_eq!(&out[8..32], &[7; 24]);
        assert_eq!(
            (wide(&out, 56), wide(&out, 192), wide(&out, 384)),
            (t.lost, count as u64, t.lost)
        );
        assert_eq!(out[200..232], [0; 32]);
        assert_eq!(wide(&out, 104), 410);
        assert_eq!(wide(&out, 120), [410, 420, 430, 430][i]);
        if i >= 2 {
            let v = s.loss(1, &mut d, &mut p).unwrap();
            assert_eq!((v.first, v.last(), v.id()), (42, Some(43), 12));
        }
    }
}

#[test]
fn f1_refuse_unproven_join_or_missing_measurement() {
    let mut chip = seed();
    write(&mut chip, 2).unwrap();
    let mut media = Media::new(&mut chip).unwrap();
    let mut s = Store::mount(&mut media, FMT, ID, &mut [0; PAGE], |_| true).unwrap();
    let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
    for (reason, id, seq) in [(3, 4, 2), (4, 12, 2), (4, 4, 3)] {
        d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
        assert!(s
            .account_stream(
                1,
                reason,
                Some((0, id)),
                false,
                0,
                None,
                seq,
                1,
                seq * 10,
                seq,
                1,
                &mut d,
                &mut p
            )
            .is_err());
        assert_eq!(s.losses(&mut d, &mut p).unwrap().last_id, 4);
    }
    let full = Totals {
        lost: CAPACITY as u64,
        last_id: test_id(CAPACITY as u64, 4),
        ..Totals::default()
    };
    assert!(full.next(1, false, 4, false).is_none());
    assert_eq!(full.next(1, false, 4, true).unwrap().last_id, full.last_id);
}

#[test]
fn f1_service_extension_count_and_confirmation() {
    let mut chip = Chip::default();
    let (mut d, mut p) = ([0; DESCRIPTOR], [0; PAGE]);
    let mut media = Media::new(&mut chip).unwrap();
    crate::volume::Volume {
        instance: ID,
        board: [2; 6],
        accounting_area: Some([7; 24]),
        binding: Binding {
            medium: [3; 16],
            ..B
        },
    }
    .prepare(&mut media, &mut d, &mut p)
    .unwrap();
    let mut s = Store::mount(&mut media, FMT, ID, &mut p, |_| true).unwrap();
    let mut row = [0; 2944];
    for (seq, confirmed, shared) in [(1, false, None), (2, false, Some((0, 5))), (3, true, None)] {
        d.copy_from_slice(s.active_descriptor(&mut p).unwrap());
        s.account_event_loss(
            confirmed,
            shared,
            0,
            Some(1),
            seq,
            1,
            seq,
            seq,
            1,
            &mut d,
            &mut p,
        )
        .unwrap();
        s.publish_status(&d, &mut p).unwrap();
        let t = s.losses(&mut d, &mut p).unwrap();
        assert_eq!((t.events, t.count()), (seq, if seq == 3 { 2 } else { 1 }));
        assert!(s
            .f1_loss_projection(&mut d, &mut p, &mut row)
            .unwrap()
            .is_some());
        assert_eq!(
            (wide(&row, 48), wide(&row, 408), wide(&row, 2440)),
            (seq, seq, 1)
        );
        assert_eq!(
            (wide(&row, 232), wide(&row, 1928)),
            (seq.min(2), seq.min(2))
        );
    }
    let a = s.loss(0, &mut d, &mut p).unwrap();
    let b = s.loss(1, &mut d, &mut p).unwrap();
    assert_eq!((a.id(), a.first, a.last(), b.id()), (5, 1, Some(2), 13));
    assert_eq!(a.flags & atomfast_core::loss::CONFIRMED, 0);
    assert_ne!(b.flags & atomfast_core::loss::CONFIRMED, 0);
}
