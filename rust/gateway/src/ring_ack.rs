//! UART owner only. No confirmation survives opening a volume.
//! The trusted PC must independently compare and durably archive the entire row.
//! The digest binds a receipt to a particular request. It is not authentication.
extern crate std;
use std::sync::Mutex;
use core::fmt;
use sha2::{Digest, Sha256};

type Slot = [u8; 192];
struct Ack {
    boot: u64,
    serial: u64,
    pending: Option<Slot>,
    expected: [u8; 32],
    received: [u8; 64],
    used: usize,
    ready: bool,
    last: Option<u64>,
}
impl Ack {
    const fn new(boot:u64) -> Self {
        Self { boot, serial:0, pending:None, expected:[0;32], received:[0;64], used:65, ready:false, last:None }
    }
    fn request(&mut self, old:&Slot, now:u64) -> bool {
        if self.boot==0 {return false;}
        if self.pending.as_ref()!=Some(old) {
            let Some(serial)=self.serial.checked_add(1) else {return false;};
            self.serial=serial;
            self.pending=Some(*old);
            self.expected=Sha256::new().chain_update(b"AF37-ARCHIVED\0")
                .chain_update(self.boot.to_le_bytes()).chain_update(serial.to_le_bytes())
                .chain_update(old).finalize().into();
            self.ready=false;
            self.used=65;
            self.last=None;
        }
        if self.ready || self.last.is_some_and(|t|now.saturating_sub(t)<1_000_000) {return false;}
        self.last=Some(now);
        true
    }
    fn feed(&mut self, byte:u8) {
        match byte {
            b'!' => self.used=0,
            b'\n' if self.used==64 => {
                self.used=65;
                if self.pending.is_some() && self.expected.iter().enumerate().all(|(i,b)|
                    self.received[2*i]==HEX[(b>>4) as usize] && self.received[2*i+1]==HEX[(b&15) as usize]) {
                    self.ready=true;
                }
            }
            b'0'..=b'9'|b'a'..=b'f' if self.used<64 => {self.received[self.used]=byte;self.used+=1;}
            _ => self.used=65,
        }
    }
    fn take(&mut self, old:&Slot)->bool {
        if !self.ready || self.pending.as_ref()!=Some(old) {return false;}
        self.ready=false;
        self.pending=None;
        self.used=65;
        true
    }
}
const HEX:&[u8;16]=b"0123456789abcdef";
struct Show<'a>(&'a Slot);
impl fmt::Display for Show<'_> {
    fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result {
        for b in self.0 {write!(f,"{b:02x}")?;}
        Ok(())
    }
}
#[cfg(not(test))]
static STATE:Mutex<Ack>=Mutex::new(Ack::new(0));
#[cfg(test)]
std::thread_local!{static STATE:Mutex<Ack>=const {Mutex::new(Ack::new(0))};}
fn access<T:Default>(op:impl FnOnce(&mut Ack)->T)->T {
    let run=|m:&Mutex<Ack>|m.try_lock().map(|mut state|op(&mut state)).unwrap_or_default();
    #[cfg(test)] {STATE.with(run)}
    #[cfg(not(test))] {run(&STATE)}
}
pub(crate) fn start(boot:u64) {access(|s| *s=Ack::new(boot));}
pub(crate) fn poll() {
    #[cfg(target_os="espidf")]
    access(|s|for _ in 0..96 {
        match crate::idf_f1_start::receipt_byte() {Some(b)=>s.feed(b),None=>break}
    });
}
pub(crate) fn request(old:&Slot) {
    #[cfg(target_os="espidf")]
    let now=crate::idf_f1_start::now().unwrap_or(0);
    #[cfg(not(target_os="espidf"))]
    let now=0;
    access(|s|if s.request(old,now) {
        crate::idf_f1_start::report(format_args!("ARCHIVE {} {} {}",s.boot,s.serial,Show(old)));
    });
}
pub(crate) fn permit(old:&Slot)->bool {
    poll();
    request(old);
    access(|s|s.take(old))
}
#[cfg(test)]
pub(crate) fn confirm_for_test(old:&Slot) {
    access(|s|{
        assert_eq!(s.pending.as_ref(),Some(old));
        s.feed(b'!');
        for b in s.expected {s.feed(HEX[(b>>4)as usize]);s.feed(HEX[(b&15)as usize]);}
        s.feed(b'\n');
    });
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipt_once_exact_body_and_boot() {
        let old=[19;192];
        let mut s=Ack::new(10);
        assert!(s.request(&old,0));
        assert!(!s.request(&old,999999));
        assert!(s.request(&old,1000000));
        let frame=std::format!("!{}\n",s.expected.iter().map(|b|std::format!("{b:02x}")).collect::<std::string::String>());
        for b in frame.bytes().take(65) {s.feed(b);}
        assert!(!s.take(&old));
        s.feed(b'0'); s.feed(b'\n');
        assert!(!s.take(&old));
        for b in frame.bytes(){s.feed(b);}
        assert!(!s.take(&[18;192]));
        assert!(s.take(&old));
        assert!(!s.take(&old));
        for boot in [10,11] {
            if boot==11 {s=Ack::new(boot);}
            assert!(s.request(&old,2000000));
            for b in frame.bytes(){s.feed(b);}
            assert!(!s.take(&old));
        }
    }
}
