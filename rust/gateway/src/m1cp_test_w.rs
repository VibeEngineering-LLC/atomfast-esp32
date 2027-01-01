//! Measurement-only W fixture from docs/08.md §16. It makes no claim about
//! runtime formats, signature validity, server capability or rollback safety.
const fn test_vector(ids: &[u8; 96]) -> [u8; 256] {
    let mut b = [0; 256];
    let header = *b"M1CP\x01\x00\x00\x01";
    let mut i = 0;
    while i < header.len() {
        b[i] = header[i];
        i += 1;
    }
    // Build inputs, S1 binary, measurement bootloader, in that order.
    let mut field = 0;
    while field < 3 {
        let mut nonzero = false;
        let mut j = 0;
        while j < 32 {
            let value = ids[field * 32 + j];
            nonzero |= value != 0;
            b[8 + field * 32 + j] = value;
            j += 1;
        }
        assert!(nonzero);
        field += 1;
    }
    b[104] = 1;
    b[108] = 12;
    let mut index = 0;
    while index < 12 {
        // Attempt, DB and service use v2 in W. Each mask is a LE u32.
        let mask = if matches!(index, 6 | 10 | 11) { 2 } else { 1 };
        b[112 + index * 8] = mask;
        b[116 + index * 8] = mask;
        index += 1;
    }
    b
}

// Main binary only. IDF maps this input section immediately after esp_app_desc.
// The measurement link also supplies -u m1cp_test_w to defeat section GC.
#[cfg(all(target_os = "espidf", feature = "m1cp-test-w"))]
#[used]
#[no_mangle]
#[link_section = ".rodata_custom_desc"]
pub static m1cp_test_w: [u8; 256] = test_vector(include_bytes!(env!("M1CP_TEST_W_INPUTS")));

#[cfg(test)]
mod tests {
    use super::*;
    use atomfast_gateway::compatibility::Descriptor;

    #[test]
    fn w_uses_the_existing_parser_and_all_twelve_contracts() {
        let ids = core::array::from_fn(|i| (i + 1) as u8);
        let bytes = test_vector(&ids);
        assert_eq!(&bytes[8..104], &ids);
        let w = Descriptor::parse(&bytes).unwrap();
        assert_eq!(w.build_id(), ids[..32]);
        let observed = core::array::from_fn(|i| Some(if matches!(i, 6 | 10 | 11) { 2 } else { 1 }));
        w.check_pair(&w, &observed).unwrap();
        for i in 0..12 {
            let mut bad = observed;
            bad[i] = Some(3);
            assert!(w.check_pair(&w, &bad).is_err());
        }
    }
}
