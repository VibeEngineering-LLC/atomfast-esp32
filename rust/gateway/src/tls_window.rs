//! Additional date checks on parsed X.509 dates, in UTC calendar order.
//! No callback may clear a verification error, even on a later certificate.
pub(crate) type Date = [i32; 6];
pub(crate) struct Window {
    first: Date,
    last: Date,
    leaf: bool,
    failed: bool,
}
impl Window {
    pub(crate) fn new(first: Date, last: Date) -> Option<Self> {
        (first <= last).then_some(Self {
            first,
            last,
            leaf: false,
            failed: false,
        })
    }
    pub(crate) fn covers(&self, from: Date, to: Date) -> bool {
        from <= self.first && self.last <= to
    }
    pub(crate) fn observe(
        &mut self,
        depth: i32,
        from: Date,
        to: Date,
        mut flags: u32,
        future: u32,
        expired: u32,
    ) -> u32 {
        if from > self.first {
            flags |= future;
        }
        if to < self.last {
            flags |= expired;
        }
        self.leaf |= depth == 0;
        self.failed |= depth < 0 || flags != 0;
        flags
    }
    pub(crate) fn accepted(&self, library_flags: u32) -> bool {
        self.leaf && !self.failed && library_flags == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIRST: Date = [2028, 12, 31, 23, 59, 59];
    const LAST: Date = [2029, 1, 1, 0, 0, 1];
    const MID: Date = [2029, 1, 1, 0, 0, 0];

    #[test]
    fn tls_requires_leaf_and_clean_library_result() {
        assert!(Window::new(LAST, FIRST).is_none());
        let mut w = Window::new(FIRST, LAST).unwrap();
        assert!(w.covers(FIRST, LAST));
        assert!(!w.accepted(0));
        assert_eq!(w.observe(1, FIRST, LAST, 0, 1, 2), 0);
        assert!(!w.accepted(0));
        assert_eq!(w.observe(0, FIRST, LAST, 4, 1, 2), 4);
        assert!(!w.accepted(4));
        assert!(!w.accepted(0));
    }

    #[test]
    fn tls_requires_full_session_for_every_certificate() {
        let mut w = Window::new(FIRST, LAST).unwrap();
        assert!(!w.covers(FIRST, MID));
        assert!(!w.covers(MID, LAST));
        assert_eq!(w.observe(2, FIRST, MID, 4, 1, 2), 6);
        assert_eq!(w.observe(1, MID, LAST, 0, 1, 2), 1);
        assert_eq!(w.observe(0, FIRST, LAST, 0, 1, 2), 0);
        assert!(!w.accepted(0));
        let mut valid = Window::new(FIRST, LAST).unwrap();
        assert_eq!(valid.observe(0, FIRST, LAST, 0, 1, 2), 0);
        assert!(valid.accepted(0));
        assert!(!valid.accepted(8));
    }
}
