
#[cfg(kani)]
mod verification {
    use super::*;

    fn state() -> (Window, usize) {
        let inspect: bool = kani::any();
        let limit = if inspect { 119 } else { 535 };
        let len: usize = kani::any();
        kani::assume(len <= limit);
        let w = Window {
            buf: kani::any(),
            len,
            mode: if inspect { Mode::Inspect } else { Mode::Release },
            last_us: kani::any(),
            closed: kani::any(),
        };
        (w, limit)
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn step() {
        let (mut w, limit) = state();
        let t: u64 = kani::any();
        let v: u8 = kani::any();
        let i: usize = kani::any();
        kani::assume(i < 535);
        let old = w.buf[i];
        let n = w.len;
        let mode = w.mode;
        let running = !w.closed && t >= w.last_us;
        let time = if running { t } else { w.last_us };
        let early = t < 500_000;
        let append = running && early && n < limit;
        w.byte(t, v);
        assert!(w.mode == mode && w.last_us == time);
        assert!(w.closed == (!running || (early && n == limit)));
        assert!(w.len == n + usize::from(append) && w.len <= limit, "byte count");
        assert!(w.buf[i] == if append && n == i { v } else { old });
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn close() {
        let (mut w, limit) = state();
        let t: u64 = kani::any();
        let n = w.len;
        let time = w.last_us;
        let mode = w.mode;
        let open = !w.closed && t >= 500_000 && t >= time;
        let i: usize = kani::any();
        kani::assume(i < 535);
        let old = w.buf[i];
        let start = w.buf.as_ptr();
        match w.finish(t) {
            Decision::Verify(data) => {
                assert!(open && n == limit);
                assert!(data.len() == n && data.as_ptr() == start);
                if i < n {
                    assert!(data[i] == old);
                }
            }
            Decision::Normal => assert!(open && limit == 119 && n == 0),
            Decision::Stop => assert!(!open || (n != limit && (n != 0 || limit == 535))),
        }
        assert!(w.closed && w.len == n && w.last_us == time && w.mode == mode);
        assert!(w.buf[i] == old);
    }
}
