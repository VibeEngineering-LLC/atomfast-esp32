#[test]
fn s1_regions_are_aligned_and_leave_the_update_journal_clear() {
    let number = |s: &str| u32::from_str_radix(s.strip_prefix("0x").unwrap(), 16).unwrap();
    let mut cursor = 0x9000;
    let mut slots = 0;
    let csv = include_str!("../partitions.csv");
    assert_eq!(csv.lines().count(), 15);
    for line in csv.lines() {
        let cols: Vec<_> = line.split(',').collect();
        assert_eq!(cols.len(), 6);
        let start = number(cols[3]);
        let size = number(cols[4]);
        if cursor == 35 * 4096 {
            cursor += 3 * 4096;
        }
        assert_eq!(start, cursor);
        assert_eq!(size % 4096, 0);
        assert!(size > 0);
        if cols[1] == "app" {
            assert_eq!(start % 65536, 0);
            assert_eq!(size, 5 * 1024 * 1024);
            slots += 1;
        }
        if cols[0] == "afm1" {
            assert_eq!(size / 4096, atomfast_core::retention::PROFILE_PAGES as u32);
        }
        cursor += size;
    }
    assert_eq!(slots, 2);
    assert_eq!(cursor, 32 * 1024 * 1024);
}
