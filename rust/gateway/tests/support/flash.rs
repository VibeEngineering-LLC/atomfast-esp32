use atomfast_core::afm::{Format, Page};
use atomfast_gateway::media::{Flash, Partition, PAGE};
use std::collections::BTreeMap;
pub const FMT: Format = Format {
    afm1_r1: true,
    version: 1,
    flags: 0,
};
pub const ID: [u8; 24] = [5; 24];
#[derive(Default, Clone)]
pub struct Chip {
    pub pages: BTreeMap<u32, Page>,
    pub n: usize,
    pub cut: usize,
    pub limit: usize,
}
impl Chip {
    fn write(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
        assert_eq!(b.len(), PAGE);
        self.n += 1;
        let fail = self.n == self.cut;
        let size = if fail { self.limit } else { PAGE };
        self.pages.entry(p.base + o).or_insert([255; PAGE])[..size].copy_from_slice(&b[..size]);
        if fail {
            Err(())
        } else {
            Ok(())
        }
    }
}
impl Flash for &mut Chip {
    type Error = ();
    fn check_s1(&mut self, _: u32, _: Partition) -> Result<(), ()> {
        Ok(())
    }
    fn read(&mut self, p: Partition, o: u32, b: &mut [u8]) -> Result<(), ()> {
        let i = o as usize % PAGE;
        match self.pages.get(&(p.base + o - i as u32)) {
            Some(v) => b.copy_from_slice(&v[i..i + b.len()]),
            None => b.fill(255),
        }
        Ok(())
    }
    fn erase_sector(&mut self, p: Partition, o: u32) -> Result<(), ()> {
        self.write(p, o, &[255; PAGE])
    }
    fn program(&mut self, p: Partition, o: u32, b: &[u8]) -> Result<(), ()> {
        self.write(p, o, b)
    }
}
