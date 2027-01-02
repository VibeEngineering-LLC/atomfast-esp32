//! F1-local only. The original body remains untouched until the trailer is ready.
use super::{Client, RESERVED, TX};
use std::io::{self, Write};

const CHUNK: usize = 4096;
const LIMIT: usize = 64 * 1024;
#[cfg(target_os="espidf")]
const WORK: usize = 192 * 1024 + 3;
#[cfg(not(target_os="espidf"))]
const WORK: usize = 0; // host oracle needs no ROM workspace

pub(super) fn fits(n: usize) -> bool {
    (8192+18..=LIMIT).contains(&n) && n * 2 + WORK <= TX
}

fn quality(s:&str) -> Option<bool> {
    let (a,b)=s.split_once('.').unwrap_or((s,""));
    if b.len()>3 || !b.bytes().all(|x|x.is_ascii_digit()) {return None;}
    match a {
        "0" => Some(b.bytes().any(|x|x!=b'0')),
        "1" if b.bytes().all(|x|x==b'0') => Some(true),
        _ => None,
    }
}

pub(super) fn accepts(raw:&[u8]) -> bool {
    let Some(end)=raw.windows(4).position(|s|s==b"\r\n\r\n") else{return false};
    let Ok(head)=core::str::from_utf8(&raw[..end]) else{return false};
    let mut fields=head.split("\r\n").skip(1).filter_map(|line| {
        let (k,v)=line.split_once(':')?;
        k.eq_ignore_ascii_case("Accept-Encoding").then_some(v)
    });
    let Some(field)=fields.next() else{return false};
    if fields.next().is_some(){return false}
    let mut seen=false;
    for item in field.split(',') {
        let (coding,positive)=if let Some((name,param))=item.split_once(';') {
            let Some((key,val))=param.trim().split_once('=') else{return false};
            if !key.eq_ignore_ascii_case("q"){return false}
            let Some(q)=quality(val) else{return false};
            (name.trim(),q)
        } else {(item.trim(),true)};
        if coding.is_empty() || !coding.bytes().all(|x|x.is_ascii_alphanumeric() || x==b'-' || x==b'*') {return false}
        if coding.eq_ignore_ascii_case("gzip") {
            if seen || !positive {return false}
            seen=true;
        }
    }
    seen
}

// During compression, remaining is the original size, sent is the input
// cursor and end is the output cursor. CRC occupies the first four reserved header bytes, then a format flag.
pub(super) fn begin(c:&mut Client,tx:&mut [u8],len:usize,binary:bool) {
    c.zipping=true;
    c.remaining=len;
    c.sent=0;
    c.end=10;
    tx[..4].fill(0);
    tx[4]=binary as u8;
    tx[RESERVED+len..RESERVED+len+10].copy_from_slice(&[31,139,8,0,0,0,0,0,4,255]);
}

#[cfg(target_os="espidf")]
use crate::idf_f1_start::deflate_block;

#[cfg(all(not(target_os="espidf"),not(test)))]
fn deflate_block(_: &mut [u8],_:&[u8],_:&mut [u8],_:bool,_:&mut u32)->usize{0}

#[cfg(test)]
fn deflate_block(_: &mut [u8],_:&[u8],_:&mut [u8],_:bool,_:&mut u32)->usize{0}

fn block(c:&mut Client,tx:&mut [u8])->Option<bool>{
    let n=c.remaining;
    let next=(c.sent+CHUNK).min(n);
    let last=next==n;
    let (head,body)=tx.split_at_mut(RESERVED);
    let (raw,tail)=body[..TX].split_at_mut(n);
    let (output,scratch)=tail.split_at_mut(n);
    let skip=(4-scratch.as_ptr() as usize%4)%4;
    let mut crc=u32::from_le_bytes(head[..4].try_into().ok()?);
    let avail=output.get_mut(c.end..n-8)?;
    let size=deflate_block(scratch.get_mut(skip..)?,&raw[c.sent..next],avail,last,&mut crc);
    if size==0 || size>=avail.len() || (!last && !avail[..size].ends_with(&[0,0,255,255])) { return None; }
    c.sent=next;
    c.end+=size;
    head[..4].copy_from_slice(&crc.to_le_bytes());
    if last {
        output[c.end..c.end+4].copy_from_slice(&crc.to_le_bytes());
        output[c.end+4..c.end+8].copy_from_slice(&(n as u32).to_le_bytes());
        c.end+=8;
        raw[..c.end].copy_from_slice(&output[..c.end]);
    }
    Some(last)
}

pub(super) fn step(c:&mut Client,tx:&mut [u8],now:u64)->io::Result<()> {
    c.replay_turn=Some(now);
    let binary=tx[4]!=0;
    // Two 4 KiB ROM calls per turn for F1H1 only. Keep JSON pacing intact.
    for _ in 0..if binary {2} else {1} {
        match block(c,tx) {
            Some(false)=>continue,
            Some(true)=>return frame(c,tx,c.end,true,binary),
            None=>return frame(c,tx,c.remaining,false,binary),
        }
    }
    Ok(())
}

pub(super) fn frame(c:&mut Client,tx:&mut [u8],len:usize,encoded:bool,binary:bool)->io::Result<()> {
    let mut h=&mut tx[..RESERVED];
    h.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: ")?;
    if binary {
        h.write_all(b"application/octet-stream\r\nX-Content-Type-Options: nosniff\r\n")?;
        if encoded { write!(h,"X-F1H1-Length: {}\r\n",c.remaining)?; }
    } else {
        h.write_all(b"application/json\r\n")?;
    }
    h.write_all(b"Vary: Accept-Encoding\r\n")?;
    if encoded {h.write_all(b"Content-Encoding: gzip\r\n")?;}
    write!(h,"Content-Length: {len}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n")?;
    c.zipping=false;
    c.remaining=0;
    c.sent=h.len();
    c.end=RESERVED+len;
    tx.copy_within(..RESERVED-c.sent,c.sent);
    Ok(())
}
