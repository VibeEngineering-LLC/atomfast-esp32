use atomfast_core::loss::select;
#[test]
fn prefer_complete_and_close_every_disclosable_debt() {
    let mut deps = [0; 64];
    deps[2] = 1;
    assert_eq!(select(7, 4, 5, false, &deps), Some(5));
    assert_eq!(select(7, 4, 7, false, &deps), Some(7));
    assert_eq!(select(7, 0, 7, false, &deps), None);
    assert_eq!(select(7, 0, 7, true, &deps), Some(7));
    assert_eq!(select(7, 0, 5, true, &deps), None);
    deps[0] = 2;
    assert_eq!(select(7, 4, 5, false, &deps), None);
    deps[0] = 4;
    assert_eq!(select(7, 4, 5, false, &deps), Some(5));
    deps[2] = u64::MAX;
    assert_eq!(select(7, 4, 7, false, &deps), None);
    assert_eq!(select(7, 6, 7, false, &deps), Some(2));
    deps[2] = 8;
    assert_eq!(select(7, 6, 7, false, &deps), Some(2));
    assert_eq!(select(7, 8, 7, false, &deps), None);
}
#[test]
fn longest_chain_reaches_bit_63_without_releasing_a_forbidden_row() {
    let mut deps = [0; 64];
    for i in 0..63 {
        deps[i] = 1u64 << (i + 1);
    }
    assert_eq!(
        select(u64::MAX, 1, u64::MAX - (1 << 63), false, &deps),
        None
    );
    assert_eq!(select(u64::MAX, 1, u64::MAX, false, &deps), Some(u64::MAX));
    assert_eq!(
        select(u64::MAX, 1 | (1 << 63), u64::MAX - 2, false, &deps),
        Some(1 << 63)
    );
}
