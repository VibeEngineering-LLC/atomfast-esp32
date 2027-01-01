use std::{io::{self,Write},vec::Vec};

const LIMIT:usize=20;
struct Row { ssid:[u8;33], len:usize, rssi:i8, auth:u32 }
#[derive(Default)]
pub(super) struct Survey {
    rows:Vec<Row>,
    generation:u32,
    error:bool,
    active:bool,
    requested:bool,
    initialized:bool,
    due:u64,
    deadline:u64,
    disabled:bool,
}
impl Survey {
    fn push(&mut self,ssid:[u8;33],rssi:i8,auth:u32) {
        let Some(len)=ssid.iter().position(|&c|c==0) else{return};
        let Ok(s)=core::str::from_utf8(&ssid[..len]) else{return};
        if len==0 || s.chars().any(char::is_control) || self.rows.len()>=LIMIT
            || self.rows.iter().any(|r|r.auth==auth && r.ssid[..r.len]==ssid[..len]) {return}
        self.rows.push(Row{ssid,len,rssi,auth});
    }
    pub(super) fn compatible(&self,body:&[u8])->bool {
        let Some(req)=crate::wifi_request::parse(body) else{return false};
        let c=req.credentials();
        let pass=c.passphrase_len();
        let mut found=false;
        let mut secure=false;
        let mut supported=false;
        for r in self.rows.iter().filter(|r| &r.ssid[..r.len]==c.ssid()) {
            found=true;
            secure |= r.auth!=0;
            supported |= match r.auth {
                0 => pass==0,
                3|4|7 => pass>=8,
                6 => (8..=63).contains(&pass),
                _ => false,
            };
        }
        // Unknown SSIDs retain manual entry, including hidden networks.
        !found || (supported && (!secure || pass!=0))
    }
    fn json(&self,mut out:&mut [u8])->io::Result<usize>{
        let total=out.len();
        write!(out,r#"{{"ok":true,"scanning":{},"generation":{},"error":{},"networks":["#,
            self.active||self.requested,self.generation,self.error)?;
        for (i,r) in self.rows.iter().enumerate(){
            if i!=0 {out.write_all(b",")?}
            out.write_all(br#"{"ssid":""#)?;
            for &b in &r.ssid[..r.len] {
                if b==b'"'||b==92 {out.write_all(&[92])?}
                out.write_all(&[b])?;
            }
            write!(out,r#"","rssi":{},"auth":{}}}"#,r.rssi,r.auth)?;
        }
        out.write_all(b"]}")?;
        Ok(total-out.len())
    }
    pub(super) fn reply(&mut self,refresh:bool,out:&mut[u8])->super::Reply {
        if refresh && !self.disabled && !self.active { self.requested=true; }
        self.json(out).map(|n|(200,n)).unwrap_or_else(|_|super::fail(out,503))
    }
    fn begin(&mut self,now:u64,enabled:bool)->bool {
        if !enabled || self.disabled || self.active {return false}
        if !self.initialized {
            self.initialized=true;
            self.requested=true;
            self.due=now.saturating_add(6_000_000);
        }
        if !self.requested || now<self.due {return false}
        self.active=true;
        self.requested=false;
        self.deadline=now.saturating_add(12_000_000);
        self.due=now.saturating_add(5_000_000);
        true
    }
    fn end(&mut self,status:i32){
        self.active=false;
        self.error=status!=0;
        if self.error {self.rows.clear()} else {self.generation=self.generation.saturating_add(1)}
        crate::idf_f1_start::report(format_args!("SCAN status={} count={}",status,self.rows.len()));
    }
}

#[cfg(target_os="espidf")]
impl Survey {
        fn read(&mut self)->i32 {
            self.rows.clear();
            if self.rows.try_reserve_exact(LIMIT).is_err() {return esp_idf_sys::ESP_ERR_NO_MEM}
            crate::idf_wifi::scan::records(LIMIT as u8,|ssid,rssi,auth|self.push(ssid,rssi,auth))
        }
        pub(crate) fn tick(&mut self,now:u64,enabled:bool){
            use crate::idf_wifi::scan;
            if enabled && !self.initialized && !self.disabled {
                let rc=scan::register();
                if rc!=0 {self.disabled=true;self.end(rc);return}
            }
            if self.begin(now,enabled){
                let rc=scan::start(LIMIT as u8);
                if rc!=0 {self.end(rc);return}
                crate::idf_f1_start::report(format_args!("SCAN started"));
            }
            if !self.active {return}
            let rc=match scan::event(){
                0 if now<self.deadline=>return,
                0=>{
                    // Never attribute a late event to another generation.
                    self.disabled=true;
                    scan::stop();
                    esp_idf_sys::ESP_ERR_TIMEOUT
                }
                1 if enabled=>self.read(),
                _=>esp_idf_sys::ESP_FAIL,
            };
            if rc!=0 {scan::clear();}
            self.end(rc);
        }
    }
#[cfg(test)]
mod tests {
    use super::*;
    fn name(s:&str)->[u8;33]{
        let mut a=[0;33]; a[..s.len()].copy_from_slice(s.as_bytes());a
    }
    #[test]
    fn async_scan_cache_and_selection(){
        let mut s=Survey::default();
        assert!(!s.begin(0,false));
        assert!(!s.begin(100,true));
        assert!(s.begin(6_000_100,true));
        assert!(!s.begin(7_000_100,true));
        s.push(name(""),-66,0);
        s.push([255;33],-22,3);
        s.push(name("lab"),-40,3);
        s.push(name("lab"),-65,3);
        s.push(name("н\\\""),-44,0);
        s.push(name("bad"),-40,5);
        s.push(name("lab"),-10,0);
        s.end(0);
        let mut out=[0;4096];
        let n=s.reply(false,&mut out).1;
        let json:serde_json::Value=serde_json::from_slice(&out[..n]).unwrap();
        assert_eq!(json["networks"].as_array().unwrap().len(),4);
        assert_eq!(json["networks"][1]["ssid"],"н\\\"");
        assert_eq!(json["networks"][0]["rssi"],-40);
        assert_eq!(json["generation"],1);
        assert!(s.compatible(br#"{"ssid":"lab","pass":"abcdefgh"}"#));
        assert!(!s.compatible(br#"{"ssid":"lab","pass":""}"#));
        assert!(!s.compatible(br#"{"ssid":"bad","pass":"abcdefgh"}"#));
        assert!(s.compatible(br#"{"ssid":"hidden","pass":"abcdefgh"}"#));
        assert_eq!(s.reply(false,&mut out[..16]).0,503);
        assert!(!s.begin(12_000_100,true));
        s.reply(true,&mut out);
        assert!(s.begin(12_000_101,true));
        s.end(-1);
        assert!(s.error && s.rows.is_empty());
    }
}
