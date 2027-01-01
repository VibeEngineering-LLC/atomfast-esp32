use super::*;
use atomfast_gateway::f1_service::storage::FlashIo;
use core::cell::RefCell;
struct Memory {
    bytes:RefCell<Vec<u8>>,
    changes:RefCell<Vec<(u32,usize)>>,
    fault:u8,
}
const TARGET:u32=0x540000;
impl FlashIo for Memory {
    fn identity(&self)->Option<([u8;6],u32)>{
        Some(([3;6], if self.fault==1{TARGET}else{0x40028}))
    }
    fn read(&self,a:u32,b:&mut [u8])->bool{
        let start=a as usize;
        b.copy_from_slice(&self.bytes.borrow()[start..start+b.len()]);
        true
    }
    fn erase(&self,a:u32)->bool{
        assert_eq!(a%4096,0);
        self.changes.borrow_mut().push((a,4096));
        if a==TARGET && self.fault==2{return false;}
        let start=a as usize;
        self.bytes.borrow_mut()[start..start+BLOCK].fill(255);
        if a==TARGET && self.fault==3{self.bytes.borrow_mut()[start+4095]=0;}
        true
    }
    fn program(&self,a:u32,b:&[u8])->bool{
        self.changes.borrow_mut().push((a,b.len()));
        let start=a as usize;
        let mut bytes=self.bytes.borrow_mut();
        let dst=&mut bytes[start..start+b.len()];
        assert!(dst.iter().all(|&v|v==255));
        dst.copy_from_slice(b);
        if a==TARGET && self.fault==4{dst[BLOCK-1]^=1;}
        !(matches!((self.fault,a),(5,TARGET)|(6,0x24080)|(7,0x11000)))
    }
    fn authenticated(&self,image:Image,n:usize)->bool{
        if self.fault==8{return false;}
        if image.slot==Slot::Zero{return image.sha256==[2;32] && n==17*BLOCK;}
        let start=TARGET as usize;
        Sha256::digest(&self.bytes.borrow()[start..start+n])[..]==image.sha256
    }
}
#[test]
fn flash_binding_bounds_and_uncertain_effects(){
    use log::Pages;
    for fault in 0..=10{
        let b=request(Slot::Zero);
        let mut early=b.pin.selected_at;
        let mut ring=Ring(vec![255;3*BLOCK]);
        assert!(log::initialize(&mut ring,early.working));
        let mut bytes=vec![255;0xa40000];
        bytes[0x10000..0x10020].copy_from_slice(&otadata::initial(early.working));
        bytes[log::BASE as usize..log::END as usize].copy_from_slice(&ring.0);
        bytes[0x40000..TARGET as usize].fill(0x5a);
        if fault==9{early.generation+=1;}
        if fault==10{bytes[0x11fff]=1;}
        let mut flash=Memory{bytes:RefCell::new(bytes),changes:RefCell::new(Vec::new()),fault};
        let power=Cell::new(Some(b));let mut owner=SessionState::new(b,&power);
        let mut table=[[0;32];17];
        let mut r=Return::select(&mut owner,b).unwrap();
        r.inspect(&mut table,&mut Stream(b,None),Auth(b)).unwrap();
        let result=r.apply_to(&mut flash,early,&mut Stream(b,None),Auth(b),&mut [0;BLOCK]);
        assert_eq!(result.is_ok(),fault==0,"fault {fault}");
        let changed=flash.changes.borrow();
        assert!(changed.iter().all(|&(a,n)|{
            let end=a+n as u32;
            (a>=0x24000&&end<=0x26000)||(a>=TARGET&&end<=0xa40000)||(a>=0x11000&&end<=0x12000)
        }));
        assert!(flash.bytes.borrow()[0x40000..TARGET as usize].iter().all(|v|*v==0x5a));
        if matches!(fault,1|8|9|10){assert!(changed.is_empty());}
        if matches!(fault,2..=5|6){
            assert!(!changed.iter().any(|(a,_)|*a==0x11000||*a==0x25000));
            if fault==6{assert!(!changed.iter().any(|(a,_)|*a>=TARGET));}
            ring.0.copy_from_slice(&flash.bytes.borrow()[log::BASE as usize..log::END as usize]);
            assert_eq!(log::load(&ring).unwrap().phase,Phase::Writing(b.pin.selection.candidate));
        }
        if fault==7{assert_eq!(changed.iter().filter(|v|**v==(0x11000,32)).count(),1);}
        if fault==0{
            assert_eq!(changed.last(),Some(&(0x11000,32)));
            assert_eq!(changed.iter().filter(|(a,_)|*a>=TARGET).count(),1280+17);
        }
    }
}
