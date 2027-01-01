//! Physical S1 boundaries shared by the IDF adapter and host fault tests.
//! No public constructor for an unrestricted target writer.
use super::{startup,Binding,Return,Slots,Status,Transfer};
use crate::{s1, update::{log::{self,Pages}, otadata::{self,Device},upload::{BLOCK,Error,Verifier},Journal,Image,Phase,Slot,Selection}};
use core::cell::Cell;

const SECTOR:u32=BLOCK as u32;
const OTA:u32=0x10000;

/// Default unencrypted flash. Only the privately constructed IDF endpoint
/// implements these operations on a target. Identity checks all of S1.
pub trait FlashIo {
    fn identity(&self)->Option<([u8;6],u32)>;
    fn read(&self,address:u32,buf:&mut [u8])->bool;
    fn erase(&self,address:u32)->bool;
    fn program(&self,address:u32,bytes:&[u8])->bool;
    fn authenticated(&self,image:Image,bytes:usize)->bool;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    BeforeB, Body(u32), Seal(u32), WrittenB, Write(usize), Read(usize), ReadBack, Ready, Done, Failed,
}
pub(crate) struct Storage<'a,F> {
    io:&'a F,
    b:Binding<'a>,
    pc:u32,
    base:u32,
    pair:otadata::Pair,
    stage:Cell<Stage>,
}
pub(crate) struct Log<'a,F>(&'a Storage<'a,F>);
pub(crate) struct Inactive<'a,F>(&'a Storage<'a,F>);

fn base(slot:Slot)->u32{
    if slot==Slot::Zero {0x40000} else {0x540000}
}
fn entries(io:&impl FlashIo)->Option<otadata::Pair>{
    let mut pair=[[0;32];2];
    let mut buf=[0;128];
    for (i,row) in pair.iter_mut().enumerate(){
        for offset in (0..BLOCK).step_by(128){
            if !io.read(OTA+(i*BLOCK+offset) as u32,&mut buf){return None;}
            if offset==0{
                row.copy_from_slice(&buf[..32]);
                buf[..32].fill(255);
            }
            if buf!=[255;128]{return None;}
        }
    }
    Some(pair)
}

impl<'a,F:FlashIo> Storage<'a,F>{
    pub(crate) fn open(io:&'a mut F, early:Journal,b:Binding<'a>)->Option<Self>{
        if !b.valid() || early!=b.pin.selected_at {return None;}
        let (board,pc)=io.identity()?;
        let w=early.working;
        let pair=entries(io)?;
        if &board!=b.origin.board || startup::classify(early,&pair,w,pc)?!=startup::Start::Working
            || pc.checked_sub(base(w.slot))? as usize>=b.pin.working_bytes-BLOCK {return None;}
        let ota=s1::expected(2)?;
        if !ota.matches(b"otadata",1,0,OTA,2*SECTOR) {return None;}
        for (index,slot,name) in [(10,Slot::Zero,b"ota_0"),(11,Slot::One,b"ota_1")]{
            if !s1::expected(index)?.matches(name,0,index as u32+6,base(slot),0x500000){return None;}
        }
        let storage=Self{io,b,pc,base:base(b.pin.selection.candidate.slot),pair,stage:Cell::new(Stage::BeforeB)};
        (log::load(&Log(&storage))?==early).then_some(storage)
    }
    pub(crate) fn parts(&self)->(Log<'_,F>,Inactive<'_,F>){(Log(self),Inactive(self))}
    fn current(&self)->bool{
        self.io.identity()==Some((*self.b.origin.board,self.pc)) && entries(self.io)==Some(self.pair)
    }
    fn journal(&self, delta:u64)->Journal{
        let p=self.b.pin.selection;
        let mut j=self.b.pin.selected_at;
        j.generation+=delta;
        if delta!=0{
            j.operation=p.session.operation;
            j.phase=if delta==1{Phase::Writing(p.candidate)}else{Phase::Ready(p.candidate)};
        }
        j
    }
    fn same(&self,delta:u64)->bool{log::load(&Log(self))==Some(self.journal(delta))}
    fn blank(&self,at:u32)->bool{
        let mut check=[0;128];
        (0..SECTOR).step_by(128).all(|n|self.io.read(at+n,&mut check)&&check==[255;128])
    }
    fn erase_checked(&self,at:u32)->bool{
        self.io.erase(at) && self.blank(at)
    }
    fn program_checked(&self,at:u32,data:&[u8])->bool{
        if !self.io.program(at,data){return false;}
        let mut buf=[0;128];
        data.chunks(128).enumerate().all(|(i,chunk)|{
            let read=&mut buf[..chunk.len()];
            self.io.read(at+(i*128) as u32,read) && read==chunk
        })
    }
    fn advance(&self,next:Stage)->bool{self.stage.set(next);true}
}

impl<F:FlashIo> Pages for Log<'_,F>{
    fn read(&self,at:u32,b:&mut [u8])->bool{
        at>=log::BASE && !b.is_empty() && b.len()<=128 &&
            at.checked_add(b.len() as u32).is_some_and(|end|end<=log::END) && self.0.io.read(at,b)
    }
    fn erase_sector(&mut self,at:u32)->bool{
        let s=self.0;
        let delta=match s.stage.replace(Stage::Failed){
            Stage::BeforeB=>0,Stage::ReadBack=>1,_=>return false
        };
        let next=log::BASE+(s.journal(delta).generation%3) as u32*SECTOR;
        at==next && s.current() && s.same(delta) && s.erase_checked(at) && s.advance(Stage::Body(at))
    }
    fn program(&mut self,at:u32,bytes:&[u8])->bool{
        let s=self.0;
        let next=match s.stage.replace(Stage::Failed){
            Stage::Body(a) if a==at && bytes.len()==128 => Stage::Seal(a),
            Stage::Seal(a) if a+128==at && bytes.len()==16 => {
                if a==log::BASE+(s.journal(0).generation%3) as u32*SECTOR {Stage::WrittenB} else {Stage::Ready}
            }
            _=>return false
        };
        s.program_checked(at,bytes) && s.advance(next)
    }
}
impl<F:FlashIo> Slots for Inactive<'_,F>{
    fn erase_slot(&mut self,slot:Slot)->bool{
        let s=self.0;
        s.stage.replace(Stage::Failed)==Stage::WrittenB && slot==s.b.pin.selection.candidate.slot
            && s.current() && s.same(1)
            && (0..0x500000).step_by(BLOCK).all(|offset|s.erase_checked(s.base+offset))
            && s.advance(Stage::Write(0))
    }
    fn write_block(&mut self,slot:Slot,n:usize,b:&[u8;BLOCK])->bool{
        let s=self.0;
        let count=s.b.pin.selection.bytes/BLOCK;
        if s.stage.replace(Stage::Failed)!=Stage::Write(n) || slot!=s.b.pin.selection.candidate.slot || n>=count{return false;}
        let a=s.base+(n*BLOCK) as u32;
        s.blank(a) && s.program_checked(a,b) && s.advance(if n+1==count {Stage::Read(0)}else{Stage::Write(n+1)})
    }
    fn read_block(&mut self,slot:Slot,n:usize,b:&mut [u8;BLOCK])->bool{
        let s=self.0;
        let count=s.b.pin.selection.bytes/BLOCK;
        s.stage.replace(Stage::Failed)==Stage::Read(n) && slot==s.b.pin.selection.candidate.slot &&
            n<count && s.io.read(s.base+(n*BLOCK) as u32,b) &&
            s.advance(if n+1==count {Stage::ReadBack}else{Stage::Read(n+1)})
    }
}
impl<F:FlashIo> Device for Inactive<'_,F>{
    fn entries(&self)->Option<otadata::Pair>{
        let pair=entries(self.0.io)?;
        (self.0.stage.get()==Stage::Done || pair==self.0.pair).then_some(pair)
    }
    fn verified(&self,image:Image)->bool{
        let s=self.0;
        let bytes=if image==s.b.pin.selected_at.working{s.b.pin.working_bytes}
            else if image==s.b.pin.selection.candidate && matches!(s.stage.get(),Stage::ReadBack|Stage::Ready){s.b.pin.selection.bytes}
            else{return false;};
        s.io.authenticated(image,bytes)
    }
    fn replace(&mut self,index:usize,row:otadata::Entry)->bool{
        let s=self.0;
        if s.stage.replace(Stage::Failed)!=Stage::Ready || index>=2 || !s.current() || !s.same(2){return false;}
        let mut expected=s.pair;
        expected[index]=row;
        let proposal=s.b.pin.selection;
        let at=OTA+index as u32*SECTOR;
        otadata::inspect(s.journal(2),&expected)==Selection::New(proposal.session.operation,proposal.candidate.slot)
            && s.erase_checked(at) && s.program_checked(at,&row) && entries(s.io)==Some(expected)
            && s.advance(Stage::Done)
    }
}

#[cfg(not(target_os="espidf"))]
impl Return<'_,'_>{
    /// Host fault harness. Target entry always uses the private SDK driver.
    pub fn apply_to(self, io:&mut impl FlashIo,early:Journal,second:&mut dyn Transfer,verifier:impl Verifier,block:&mut [u8;BLOCK])->Result<Status,Error>{
        let storage=Storage::open(io,early,self.binding).ok_or(Error::Denied)?;
        let (mut pages,mut slots)=storage.parts();
        self.apply(&mut pages,&mut slots,second,verifier,block)
    }
}
