//! M1 history plans (af08-transfer.md, history R and its provenance).
//! Fixed-size form only. Longer names require separate, budgeted storage.
//! The owner verifies the original stream and version digest at creation,
//! and checks immutable plan identity on import. This codec never rehashes.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryPlan {
    pub id: u64,
    pub revision: u64,
    pub series: u64,
    /// Half-open interval in whole UTC seconds.
    pub from: i64,
    pub to: i64,
    /// Original input stream number, never the local result catalog index.
    pub stream: u32,
    pub name: [u8; 34],
    pub len: u8,
    pub digest: [u8; 32],
}

impl HistoryPlan {
    pub fn name(&self) -> Option<&str> {
        let len = usize::from(self.len);
        let name = self.name.get(..len)?;
        if name.contains(&0) || self.name[len..].iter().any(|&b| b != 0) {
            return None;
        }
        core::str::from_utf8(name).ok()
    }

    fn validate(&self) -> Option<()> {
        if self.id == 0
            || self.revision == 0
            || self.series == 0
            || self.stream == 0
            || self.from >= self.to
        {
            return None;
        }
        // The exported duration in milliseconds must be representable.
        self.to.abs_diff(self.from).checked_mul(1000)?;
        self.name()?;
        Some(())
    }

    /// Check a structurally reviewed local parent against its immutable plan.
    /// The result stream is not the input stream. Neither the input keys nor
    /// their digest can be recovered from the measurement totals.
    pub fn matches_result(&self, r: &crate::measure_record::Record) -> bool {
        if self.validate().is_none() || self.from.checked_mul(1_000_000).is_none() {
            return false;
        }
        let Some(end_utc) = self.to.checked_mul(1_000_000) else {
            return false;
        };
        let Some(duration) = self.to.abs_diff(self.from).checked_mul(1_000_000) else {
            return false;
        };
        let wide = |at: usize| u64::from_le_bytes(r[at..at + 8].try_into().unwrap());
        let start = wide(88);
        let end = wide(96);
        let packets = wide(120);
        wide(176) == self.id
            && wide(184) == self.revision
            && wide(64) == self.series
            && r[72..76] == 1u32.to_le_bytes()
            && r[76..80] == 1u32.to_le_bytes()
            && r[80..84] == 10u32.to_le_bytes()
            && r[84] & 1 == 0
            && wide(248) == 1
            && wide(200) == start
            && wide(208) == end
            && wide(32) == end
            && end.checked_sub(start) == Some(duration)
            && r[56] & 1 != 0
            && matches!(r[60], 2 | 3)
            && r[40..48] == end_utc.to_le_bytes()
            && packets != 0
            && packets.checked_mul(2_000_000) == Some(wide(104))
    }

    pub fn encode(self) -> Option<[u8; 112]> {
        self.validate()?;
        let mut b = [0; 112];
        b[..8].copy_from_slice(&self.id.to_le_bytes());
        b[8..16].copy_from_slice(&self.revision.to_le_bytes());
        b[16..24].copy_from_slice(&self.series.to_le_bytes());
        b[24..32].copy_from_slice(&self.from.to_le_bytes());
        b[32..40].copy_from_slice(&self.to.to_le_bytes());
        b[40..44].copy_from_slice(&self.stream.to_le_bytes());
        b[44] = 10;
        b[45] = self.len;
        b[46..80].copy_from_slice(&self.name);
        b[80..].copy_from_slice(&self.digest);
        Some(b)
    }

    pub fn decode(b: &[u8; 112]) -> Option<Self> {
        if b[44] != 10 {
            return None;
        }
        let plan = Self {
            id: u64::from_le_bytes(b[..8].try_into().ok()?),
            revision: u64::from_le_bytes(b[8..16].try_into().ok()?),
            series: u64::from_le_bytes(b[16..24].try_into().ok()?),
            from: i64::from_le_bytes(b[24..32].try_into().ok()?),
            to: i64::from_le_bytes(b[32..40].try_into().ok()?),
            stream: u32::from_le_bytes(b[40..44].try_into().ok()?),
            len: b[45],
            name: b[46..80].try_into().ok()?,
            digest: b[80..].try_into().ok()?,
        };
        plan.validate()?;
        Some(plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference() -> HistoryPlan {
        let mut name = [0; 34];
        name[0] = b'R';
        HistoryPlan {
            id: 7,
            revision: 1,
            series: 1,
            from: 100,
            to: 104,
            stream: 3,
            name,
            len: 1,
            digest: [
                0x41, 0x86, 0x34, 0x60, 0x69, 0x49, 0x5e, 0xab, 0x4e, 0x53, 0xa6, 0xcd, 0xd2, 0x1a,
                0x81, 0x1f, 0x68, 0x5d, 0x4d, 0x43, 0x64, 0x1a, 0x44, 0x10, 0x5d, 0x2d, 0x3c, 0xec,
                0xd5, 0xa7, 0xaf, 0xa4,
            ],
        }
    }

    #[test]
    fn local_history_parent_checks_plan_time_and_attempt_without_rehashing() {
        // R from af08-transfer.md. Result stream 4, input stream 3.
        let r: crate::measure_record::Record = [
            0x04, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0xea, 0x32, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0xea,
            0x32, 0x06, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x3f, 0x00, 0x00, 0x00, 0x02, 0x01, 0xc0, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0xe1, 0xf5, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0xea,
            0x32, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x3d, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0xf4, 0x3f, 0xa8, 0xf4, 0x97, 0x9b, 0x77, 0xe3, 0xe1, 0x3f, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0xd1, 0xf1, 0x7d, 0x82, 0x55, 0x5c, 0x46, 0x40, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0xe1, 0xf5, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0xea,
            0x32, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe1, 0xf5, 0x05, 0x00, 0x00, 0x00, 0x00,
            0x80, 0x65, 0x14, 0x06, 0x00, 0x00, 0x00, 0x00, 0x80, 0x84, 0x1e, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00,
        ];
        let p = reference();
        assert!(p.matches_result(&r));
        for offset in [
            32, 40, 56, 64, 72, 76, 80, 84, 88, 96, 104, 120, 176, 184, 200, 208, 248,
        ] {
            let mut bad = r;
            bad[offset] ^= 1;
            assert!(!p.matches_result(&bad), "offset {offset}");
        }
        for quality in [0, 1, 4] {
            let mut bad = r;
            bad[60] = quality;
            assert!(!p.matches_result(&bad));
        }
        // Synthetic five-second interval with the same two packets and
        // four seconds of live time. UTC and monotonic origins may differ.
        let mut other = r;
        other[60] = 3;
        for at in [88, 200] {
            other[at..at + 8].copy_from_slice(&99_000_000u64.to_le_bytes());
        }
        other[40..48].copy_from_slice(&204_000_000i64.to_le_bytes());
        let plan = HistoryPlan {
            from: 199,
            to: 204,
            digest: [42; 32],
            ..p
        };
        assert!(plan.matches_result(&other));
        assert!(!HistoryPlan { from: 198, ..plan }.matches_result(&other));
        assert!(!HistoryPlan {
            to: i64::MAX,
            ..plan
        }
        .matches_result(&other));
    }

    #[test]
    fn reference_r_matches_wire_offsets() {
        let r = reference();
        let mut expected = [0; 112];
        expected[0] = 7;
        expected[8] = 1;
        expected[16] = 1;
        expected[24] = 100;
        expected[32] = 104;
        expected[40..47].copy_from_slice(&[3, 0, 0, 0, 10, 1, b'R']);
        expected[80..].copy_from_slice(&r.digest);
        assert_eq!(r.encode(), Some(expected));
        let saved = HistoryPlan::decode(&expected).unwrap();
        assert_eq!(saved, r);
        assert_eq!(saved.name(), Some("R"));
    }

    #[test]
    fn preserves_input_stream_without_catalog_or_raw_packets() {
        // Synthetic opaque digest, not a recomputation of the R fixture.
        let p = HistoryPlan {
            stream: 7,
            digest: [0x5a; 32],
            ..reference()
        };
        let bytes = p.encode().unwrap();
        assert_eq!(bytes[40..44], [7, 0, 0, 0]);
        assert_eq!(HistoryPlan::decode(&bytes), Some(p));
        assert_eq!(HistoryPlan::decode(&bytes).unwrap().encode(), Some(bytes));
    }

    #[test]
    fn one_second_and_full_width_utf8_name() {
        let mut p = HistoryPlan {
            id: u64::MAX,
            revision: u64::MAX,
            series: u64::MAX,
            stream: u32::MAX,
            from: -1,
            to: 0,
            len: 34,
            ..reference()
        };
        for pair in p.name.chunks_exact_mut(2) {
            pair.copy_from_slice("Я".as_bytes());
        }
        assert_eq!(p.name().unwrap().chars().count(), 17);
        assert_eq!(HistoryPlan::decode(&p.encode().unwrap()), Some(p));
        p.len = 35;
        assert!(p.name().is_none());
        assert!(p.encode().is_none());
    }

    #[test]
    fn reject_invalid_keys_intervals_mode_and_name_encoding() {
        let r = reference();
        for p in [
            HistoryPlan { id: 0, ..r },
            HistoryPlan { revision: 0, ..r },
            HistoryPlan { series: 0, ..r },
            HistoryPlan { stream: 0, ..r },
            HistoryPlan { to: 100, ..r },
            HistoryPlan { from: 105, ..r },
            HistoryPlan {
                from: i64::MIN,
                to: i64::MAX,
                ..r
            },
            HistoryPlan { len: 0, ..r },
            HistoryPlan { len: 2, ..r },
        ] {
            assert!(p.encode().is_none());
        }
        for (offset, byte) in [
            (0, 0),
            (8, 0),
            (16, 0),
            (32, 100),
            (40, 0),
            (44, 9),
            (45, 35),
            (46, 0),
            (46, 0xc2),
            (47, 1),
            (79, 1),
        ] {
            let mut b = r.encode().unwrap();
            b[offset] = byte;
            assert!(HistoryPlan::decode(&b).is_none(), "offset {offset}");
        }
    }
}
