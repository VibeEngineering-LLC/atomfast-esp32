//! Read-only BLE interruption history. The caller owns all scratch pages.
use super::{Descriptor, Flash, Journal, Page};
use crate::{
    afm_store::{ingress_log::Diagnostics, Error},
    http::{Access, Response, Writer},
};
use core::fmt::{self, Write};

fn wide(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
impl<F: Flash> Journal<'_, F> {
    pub fn gap_report<'o>(
        &mut self,
        query: &str,
        access: Access,
        d: &mut Descriptor,
        map: &mut Page,
        p: &mut Page,
        dst: &'o mut [u8],
    ) -> Response<'o> {
        let fail = |status, json: &'static [u8]| Response { status, json };
        if !access.authorized {
            return fail(401, br#"{"error":"unauthorized"}"#);
        }
        let bad = || fail(400, br#"{"error":"end"}"#);
        let Ok(end) = query.parse::<u64>() else {
            return bad();
        };
        if !query.bytes().all(|b| b.is_ascii_digit()) || (query.len() > 1 && query.starts_with('0'))
        {
            return bad();
        }
        let storage = || fail(503, br#"{"error":"storage"}"#);
        let volume = self.instance();
        let (first, last, rows) = match self.store.event_block(end, d, map, p) {
            Ok(v) => v,
            Err(Error::InvalidEdit) => return fail(409, br#"{"error":"expired"}"#),
            Err(_) => return storage(),
        };
        let Some(diag) = Diagnostics::read(d, volume) else {
            return storage();
        };
        let mut w = Writer { dst, used: 0 };
        let render = (|| -> fmt::Result {
            w.write_str(r#"{"volume":""#)?;
            for b in volume {
                write!(w, "{b:02x}")?
            }
            write!(
                w,
                r#"","boot":"{}","first":"{first}","last":"{last}","callbacks":"{}","saturated":{},"control_lost":{},"active":"{}","active_boot":"{}","active_begin":"{}","rows":["#,
                self.boot(),
                diag.callbacks,
                diag.saturated,
                diag.control_lost,
                diag.open_seq,
                diag.open_boot,
                diag.begin_us
            )?;
            for (i, b) in rows.enumerate() {
                if i > 0 {
                    w.write_str(",")?
                }
                let seq = wide(b, 8);
                let boot = wide(b, 24);
                let at = wide(b, 32);
                let data = &b[64..];
                let kind = data[0];
                let flags = data[77];
                let begin = wide(data, 16);
                let finish = wide(data, 24);
                let open = wide(data, 96);
                let known = data[4] == kind
                    && data[32..56] == volume
                    && wide(data, 88) == boot
                    && wide(data, 8) == 1
                    && data[56] == 1
                    && data[76] == 1
                    && match (kind, flags) {
                        (5, 5) => begin < at && finish == 0 && open == 0,
                        (9, 5) => begin == at && finish == 0 && open == 0,
                        (5, 7) => begin < at && finish == at && open == 0,
                        (11, 22 | 23) => {
                            open > 0
                                && open < seq
                                && data[104] == 1
                                && finish == at
                                && if flags == 22 { begin == 0 } else { begin <= at }
                        }
                        _ => false,
                    };
                if known {
                    write!(
                        w,
                        r#"{{"seq":"{seq}","boot":"{boot}","kind":{kind},"flags":{flags},"begin":"{begin}","end":"{finish}","open":"{open}"}}"#
                    )?;
                } else {
                    write!(w, r#"{{"seq":"{seq}","kind":0}}"#)?;
                }
            }
            w.write_str("]}")
        })();
        if render.is_err() {
            return fail(503, br#"{"error":"oom"}"#);
        }
        let len = w.used;
        Response {
            status: 200,
            json: &dst[..len],
        }
    }
}
