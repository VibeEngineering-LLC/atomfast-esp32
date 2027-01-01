//! Single-owner partition reads. The caller validates the entire range before
//! entry. An error invalidates the entire destination, including any prefix.
pub(crate) fn read(
    at: usize,
    dst: &mut [u8],
    oom: i32,
    mut fetch: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
) -> Result<(), i32> {
    match fetch(at, dst) {
        Err(e) if e == oom && !dst.is_empty() => buffered(at, dst, oom, fetch),
        other => other,
    }
}

// Keep the extra stack frame off the normal path. ESP-IDF 5.5.7
// esp_flash_read may need a temporary allocation for an external destination.
// Always restart at byte zero and never retry a failed chunk.
#[inline(never)]
fn buffered(
    mut at: usize,
    dst: &mut [u8],
    oom: i32,
    mut fetch: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
) -> Result<(), i32> {
    at.checked_add(dst.len()).ok_or(oom)?;
    let mut scratch = [0u8; 128];
    for chunk in dst.chunks_mut(scratch.len()) {
        let block = &mut scratch[..chunk.len()];
        fetch(at, block)?;
        chunk.copy_from_slice(block);
        at += block.len();
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    const OOM: i32 = 1;
    const IO: i32 = 2;

    #[test]
    fn read_restarts_at_original_offset_and_replaces_partial_data() {
        for len in [1usize, 127, 128, 129, 4096, 4097] {
            let mut out = std::vec![0u8;len];
            let mut calls = 0;
            let mut pos = 19;
            let base = out.as_ptr();
            let result = read(19, &mut out, OOM, |at, buf| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(at, 19);
                    assert_eq!(buf.as_ptr(), base);
                    buf.fill(0x33);
                    return Err(OOM);
                }
                assert_ne!(buf.as_ptr(), base);
                assert_eq!(at, pos);
                assert!(buf.len() <= 128);
                for b in buf {
                    *b = pos as u8;
                    pos += 1;
                }
                Ok(())
            });
            assert_eq!(result, Ok(()));
            assert_eq!(calls, 1 + len.div_ceil(128));
            assert!(out.iter().enumerate().all(|(i, b)| *b == (19 + i) as u8));
        }
    }
    #[test]
    fn no_retry_on_success_or_other_fault_and_no_recursive_fallback() {
        for first in [Ok(()), Err(IO), Err(OOM)] {
            for second in [IO, OOM] {
                let mut calls = 0;
                let mut out = [0; 4096];
                let result = read(0, &mut out, OOM, |_, _| {
                    calls += 1;
                    match calls {
                        1 => first,
                        2 => Ok(()),
                        3 => Err(second),
                        _ => panic!(),
                    }
                });
                if first == Err(OOM) {
                    assert_eq!(result, Err(second));
                    assert_eq!(calls, 3);
                } else {
                    assert_eq!(result, first);
                    assert_eq!(calls, 1);
                }
            }
        }
        assert_eq!(read(0, &mut [], OOM, |_, _| Err(OOM)), Err(OOM));
    }
}
