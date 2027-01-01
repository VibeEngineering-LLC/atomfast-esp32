//! Per-task samples. Only the owner writes each slot. HTTP never waits
//! for a writer or walks the allocator. All sizes are bytes.
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

#[cfg(any(test, target_os = "espidf"))]
pub struct Interval(pub u64);

#[cfg(any(test, target_os = "espidf"))]
impl Interval {
    pub fn ready(&self, now_us: u64) -> bool {
        now_us.saturating_sub(self.0) >= 30_000_000
    }

    pub fn due(&mut self, now_us: u64) -> bool {
        if !self.ready(now_us) {
            return false;
        }
        self.0 = now_us;
        true
    }
}

struct Slot<const N: usize> {
    at_s: AtomicU32,
    values: [AtomicU32; N],
}

impl<const N: usize> Slot<N> {
    const fn new() -> Self {
        Self {
            at_s: AtomicU32::new(0),
            values: [const { AtomicU32::new(0) }; N],
        }
    }

    // Zero marks an empty or changing slot. Valid timestamps strictly
    // increase (one writer, minimum 30 s apart, no timestamp wrap).
    #[cfg(any(test, target_os = "espidf"))]
    fn publish(&self, at_us: u64, values: [u32; N]) {
        let Ok(seconds) = u32::try_from(at_us / 1_000_000) else {
            self.at_s.store(0, SeqCst);
            return;
        };
        if seconds <= self.at_s.load(SeqCst) {
            return;
        }
        self.at_s.store(0, SeqCst);
        for (field, value) in self.values.iter().zip(values) {
            field.store(value, SeqCst);
        }
        self.at_s.store(seconds, SeqCst);
    }

    fn read(&self) -> Option<(u32, [u32; N])> {
        let at = self.at_s.load(SeqCst);
        if at == 0 {
            return None;
        }
        let data = self.values.each_ref().map(|v| v.load(SeqCst));
        (at == self.at_s.load(SeqCst)).then_some((at, data))
    }
}

static MAIN: Slot<1> = Slot::new();
static OBSERVER: Slot<1> = Slot::new();
// The existing JSON key "sntp" now reports the common thread's lifetime
// low-water mark, including delivery/TLS even after a cancelled request.
static SNTP: Slot<7> = Slot::new();

#[cfg(target_os = "espidf")]
pub const OBSERVER_STACK: usize = 7936;
#[cfg(target_os = "espidf")]
pub(crate) const NETWORK_STACK: usize = 24320;
#[cfg(target_os = "espidf")]
const _: () = {
    use esp_idf_sys as sys;
    // IDF adds TASK_EXTRA_STACK_SIZE to the configured main stack.
    // pthread uses the explicit byte count on this Xtensa target.
    assert!(core::mem::size_of::<sys::StackType_t>() == 1);
    assert!(OBSERVER_STACK >= sys::PTHREAD_STACK_MIN as usize);
    assert!(NETWORK_STACK >= sys::PTHREAD_STACK_MIN as usize);
    assert!(sys::ESP_TASK_MAIN_STACK as usize + OBSERVER_STACK + NETWORK_STACK <= 64 * 1024);
};

pub(crate) fn fields(out: &mut impl Write, now: u64) -> fmt::Result {
    render(out, now / 1_000_000, &MAIN, &OBSERVER, &SNTP)
}

fn render(
    out: &mut impl Write,
    now_s: u64,
    main: &Slot<1>,
    observer: &Slot<1>,
    sntp: &Slot<7>,
) -> fmt::Result {
    out.write_str(r#""memory_bytes":{"#)?;
    for (name, slot) in [("main", main), ("observer", observer)] {
        write!(out, r#""{name}":"#)?;
        if let Some((at, [stack])) = slot.read() {
            let age = now_s.saturating_sub(u64::from(at));
            write!(out, r#"{{"at_s":{at},"age_s":{age},"stack_min":{stack}}},"#)?;
        } else {
            out.write_str("null,")?;
        }
    }
    out.write_str(r#""sntp":"#)?;
    if let Some((at, [stack, f, l, m, pf, pl, pm])) = sntp.read() {
        let age = now_s.saturating_sub(u64::from(at));
        write!(
            out,
            r#"{{"at_s":{at},"age_s":{age},"stack_min":{stack},"internal_8bit":{{"free":{f},"largest":{l},"sum_min":{m}}},"psram_8bit":{{"free":{pf},"largest":{pl},"sum_min":{pm}}}}}"#
        )?;
    } else {
        out.write_str("null")?;
    }
    out.write_char('}')
}

#[cfg(target_os = "espidf")]
#[allow(unsafe_code)]
mod idf {
    use super::{MAIN, OBSERVER, SNTP};
    use esp_idf_sys as sys;

    fn current_stack() -> u32 {
        // SAFETY: task context only. NULL selects the calling task, never
        // a retained handle. Xtensa IDF 5.5.7 StackType_t is uint8_t.
        unsafe { sys::uxTaskGetStackHighWaterMark(core::ptr::null_mut()) }
    }

    fn heap(region: u32) -> [u32; 3] {
        // SAFETY: SDK initializes the entire integer record, even if no
        // matching heap exists. Minima are summed across matching heaps.
        let mut info = core::mem::MaybeUninit::uninit();
        let info = unsafe {
            sys::heap_caps_get_info(info.as_mut_ptr(), region | sys::MALLOC_CAP_8BIT);
            info.assume_init()
        };
        [
            info.total_free_bytes as u32,
            info.largest_free_block as u32,
            info.minimum_free_bytes as u32,
        ]
    }

    pub fn main_sample(at_us: u64) {
        MAIN.publish(at_us, [current_stack()]);
    }

    pub fn observer_sample(at_us: u64) {
        OBSERVER.publish(at_us, [current_stack()]);
    }

    pub fn idle_sample(at_us: u64) {
        let stack = current_stack();
        let [f, l, m] = heap(sys::MALLOC_CAP_INTERNAL);
        let [pf, pl, pm] = heap(sys::MALLOC_CAP_SPIRAM);
        SNTP.publish(at_us, [stack, f, l, m, pf, pl, pm]);
    }
}

#[cfg(target_os = "espidf")]
pub(crate) use idf::idle_sample;
#[cfg(target_os = "espidf")]
pub use idf::{main_sample, observer_sample};

#[cfg(test)]
mod tests {
    use super::*;
    use std::string::String;

    #[test]
    fn no_early_samples_or_catch_up_bursts() {
        let mut interval = Interval(1);
        assert!(!interval.due(30_000_000));
        assert!(interval.due(30_000_001));
        assert!(!interval.due(0));
        assert!(interval.due(300_000_000));
        assert!(!interval.due(300_000_001));
    }

    #[test]
    fn independent_tasks_and_distinct_heap_fields_include_real_zero() {
        let main = Slot::new();
        let observer = Slot::new();
        main.publish(31_000_000, [0]);
        assert_eq!(observer.read(), None);
        observer.publish(32_000_000, [801]);
        let sntp = Slot::new();
        sntp.publish(33_000_000, [802, 700, 401, 100, 8000, 5000, 1111]);
        let mut s = String::new();
        render(&mut s, 35, &main, &observer, &sntp).unwrap();
        assert_eq!(
            s,
            r#""memory_bytes":{"main":{"at_s":31,"age_s":4,"stack_min":0},"observer":{"at_s":32,"age_s":3,"stack_min":801},"sntp":{"at_s":33,"age_s":2,"stack_min":802,"internal_8bit":{"free":700,"largest":401,"sum_min":100},"psram_8bit":{"free":8000,"largest":5000,"sum_min":1111}}}"#
        );
        observer.at_s.store(0, SeqCst);
        assert_eq!(observer.read(), None);
        assert_eq!(main.read(), Some((31, [0])));
    }
}
