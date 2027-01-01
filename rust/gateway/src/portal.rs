use super::{Ipv4Addr,Method,Request,SocketAddr};
use std::net::{IpAddr,UdpSocket};
use crate::idf_f1_start::report;
// SDK3 uses the stock ESP-IDF SoftAP /24 and advertises that IP by DHCP.
// Never serve on wildcard or STA. Refuse to run under a different profile.
pub(super) const AP:Ipv4Addr=Ipv4Addr::new(192,168,4,1);
const PROBES:[&str;6]=["/generate_204","/gen_204","/hotspot-detect.html","/library/test/success.html","/connecttest.txt","/ncsi.txt"];
const HOSTS:[&str;12]=["connectivitycheck.gstatic.com","connectivitycheck.android.com","clients3.google.com","www.google.com","www.gstatic.com","captive.apple.com","www.apple.com","www.appleiphonecell.com","www.msftconnecttest.com","ipv6.msftconnecttest.com","www.msftncsi.com","dns.msftncsi.com"];
const PAGE:&str=include_str!("../../web/f1/captive.html");
fn known(s:&[u8])->bool {HOSTS.iter().any(|h|s.eq_ignore_ascii_case(h.as_bytes()))}
pub(super) fn client(peer:IpAddr)->bool{
    matches!(peer,IpAddr::V4(addr) if matches!(addr.octets(),[192,168,4,2..=254]))
}
// Only one complete IN question. Ignore optional EDNS data, never echo it.
// No compression in the question or additional questions, no recursion.
fn answer(b:&mut [u8],n:usize)->Option<usize>{
    if !(17..=512).contains(&n) || n>b.len() {return None;}
    let q=&b[..n];
    if q[2]&!1!=0 || q[3]&!0x30!=0 || q[4..11]!=[0,1,0,0,0,0,0] || q[11]>1 {return None;}
    let mut name=[0;64];
    let (mut idx,mut size)=(12,0usize);
    loop {
        let width=usize::from(*q.get(idx)?);
        idx+=1;
        if width==0 {break;}
        if width>63 {return None;}
        let label=q.get(idx..idx+width)?;
        if !label.iter().all(|b|b.is_ascii_alphanumeric()||*b==b'-') {return None;}
        if size>0 {*name.get_mut(size)?=b'.';size+=1;}
        name.get_mut(size..size+width)?.copy_from_slice(label);
        size+=width;
        idx+=width;
    }
    if !known(&name[..size]) {return None;}
    let end=idx+4;
    let kind=match q.get(idx..end)? {[0,k @ (1|28|65),0,1]=>*k,_=>return None};
    let tail=&q[end..];
    if q[11]==0 {
        if !tail.is_empty() {return None;}
    } else if tail.len()<11 || tail[..3]!=[0,0,41] || tail[5..7]!=[0,0]
        || usize::from(u16::from_be_bytes([tail[9],tail[10]]))+11!=tail.len(){return None;}
    b[2]=0x84|(b[2]&1);
    b[3]=0;
    b[6..12].fill(0);
    if kind!=1 {return Some(end);}
    b[7]=1;
    let out=b.get_mut(end..end+16)?;
    out[..12].copy_from_slice(&[192,12,0,1,0,1,0,0,0,0,0,4]);
    out[12..].copy_from_slice(&AP.octets());
    Some(end+16)
}
#[derive(Default)]
pub(super) struct Portal {
    pub(super) survey:super::survey::Survey,
    enabled:bool, socket:Option<UdpSocket>, retry:u64, ready:bool,
    dns:u32, probes:u32, pages:u32, changed:bool, next:u64
}
impl Portal {
    pub(super) fn configure(&mut self,isolated:bool,interfaces:Option<[Option<Ipv4Addr>;2]>) {
        self.enabled=isolated && interfaces==Some([None,Some(AP)]);
        if !self.enabled {self.socket=None; self.ready=false;}
    }
    pub(super) fn page(&mut self,r:&Request<'_>,local:IpAddr,peer:IpAddr,dst:&mut [u8])->Option<usize>{
        if !self.enabled || local!=AP || !client(peer) || r.method!=Method::Get {return None;}
        let host=r.host.strip_suffix(":80").unwrap_or(r.host);
        let numeric=host=="192.168.4.1";
        let path=r.path.split('?').next()?;
        let count=if path=="/captive" && numeric {&mut self.pages}
          else if PROBES.contains(&path) && (numeric||known(host.as_bytes())) {&mut self.probes}
          else {return None;};
        dst.get_mut(..PAGE.len())?.copy_from_slice(PAGE.as_bytes());
        *count=count.saturating_add(1);
        self.changed=true;
        Some(PAGE.len())
    }
    pub(super) fn tick(&mut self,now:u64,http:bool){
        #[cfg(target_os="espidf")]
        self.survey.tick(now,self.enabled);
        if !self.enabled {return;}
        if self.socket.is_none() && now>=self.retry {
            self.retry=now.saturating_add(5_000_000);
            self.socket=UdpSocket::bind((AP,53)).and_then(|s|{s.set_nonblocking(true)?;Ok(s)}).ok();
            if self.socket.is_none(){report(format_args!("PORTAL DNS unavailable"));}
        }
        let Some(s)=&self.socket else{return};
        if http && !self.ready {report(format_args!("PORTAL ready dns=53 http=80")); }
        self.ready=http;
        if !http{return;}
        let mut b=[0u8;513];
        if let Ok((n,from @ SocketAddr::V4(_)))=s.recv_from(&mut b) {
            if client(from.ip()) && from.port()!=0 {
                if let Some(len)=answer(&mut b,n) {
                    if s.send_to(&b[..len],from).ok()==Some(len) {
                        self.dns=self.dns.saturating_add(1);
                        self.changed=true;
                    }
                }
            }
        }
        if self.changed && now>=self.next {
            report(format_args!("PORTAL dns={} probes={} captive={}",self.dns,self.probes,self.pages));
            self.next=now.saturating_add(1_000_000);self.changed=false;
        }
    }
}
impl Portal {
    pub(super) fn login(&self,r:&Request<'_>,local:IpAddr,peer:IpAddr)
        ->Option<(&'static str,&'static [u8])>{
        if !self.enabled || local!=AP || !client(peer) || r.method!=Method::Get
            {return None;}
        let host=r.host.strip_suffix(":80").unwrap_or(r.host);
        if r.path=="/captive.css" && (host=="192.168.4.1" || known(host.as_bytes())) {
            return Some(("text/css",include_bytes!("../../web/f1/captive.css")));
        }
        if !matches!(r.host,"192.168.4.1"|"192.168.4.1:80") {return None;}
        // Navigation from an OS probe may have an external Origin. Never
        // dispatch data in this branch. Authenticated management stays scoped.
        match r.path {
            "/"|"/setup" =>
                Some(("text/html",include_bytes!("../../web/f1/login.html"))),
            "/login.js"=>Some(("text/javascript",include_bytes!("../../web/f1/login.js"))),
            "/login.css"=>Some(("text/css",include_bytes!("../../web/f1/login.css"))),
            _=>None,
        }
    }
    pub(super) fn isolated(&self)->bool {self.enabled}
}
