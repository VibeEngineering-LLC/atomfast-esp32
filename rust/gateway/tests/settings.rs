#[path = "support/flash.rs"]
pub mod flash;
use atomfast_core::decoder::Session;
use atomfast_gateway::{
    ble::Receiver,
    config::Selection,
    gatt::{Client, Peer},
    media::{Media, PAGE},
    radio_task::{Action, Driver, Signal, Task},
    selection_record,
    settings::*,
};
use flash::Chip;
const A: Peer = Peer {
    address: [0, 1, 2, 3, 4, 5],
    address_type: 1,
};
const B: Peer = Peer {
    address: [0, 1, 2, 3, 4, 6],
    address_type: 0,
};
struct DriverMock;
impl Driver for DriverMock {
    type Error = ();
    fn start(&mut self, r: &Receiver, s: Session, peer: Peer, c: Client) -> Result<(), ()> {
        assert!(r.owns(s) && c.owns(s, peer));
        Ok(())
    }
    fn close(&mut self, _: Session) -> Result<bool, ()> {
        panic!("unexpected close")
    }
    fn poll(&mut self, _: &mut Receiver) -> Result<Signal, ()> {
        panic!()
    }
}
fn payload(n: usize, revision: u64, peer: Option<Peer>, fill: u8) -> Vec<u8> {
    let mut bytes = vec![fill; n];
    assert!(selection_record::encode(
        &mut bytes,
        Selection {
            revision,
            device: peer.map(Peer::device)
        },
        peer
    ));
    bytes
}
fn seed(n: usize) -> Chip {
    let mut c = Chip::default();
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    assert!(load(&mut m, &mut p, None).unwrap().is_none());
    commit(&mut m, 0, &payload(n, 1, Some(A), 1), &mut p).unwrap();
    commit(&mut m, 1, &payload(n, 2, Some(B), 2), &mut p).unwrap();
    c.n = 0;
    c
}
#[test]
fn exact_capacity_and_no_partial_validation() {
    let mut c = seed(CAPACITY);
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    let mut buf = vec![0; CAPACITY];
    let saved = load(&mut m, &mut p, Some(&mut buf)).unwrap().unwrap();
    assert_eq!(buf, payload(28224, 2, Some(B), 2));
    assert_eq!(saved.len, 28224);
    assert!(matches!(
        commit(&mut m, 2, &payload(28225, 3, None, 3), &mut p),
        Err(Error::Size)
    ));
    assert!(matches!(
        commit(&mut m, 2, &payload(32, 2, None, 3), &mut p),
        Err(Error::Conflict)
    ));
    assert!(matches!(
        commit(&mut m, 1, &payload(32, 3, None, 3), &mut p),
        Err(Error::Conflict)
    ));
    assert_eq!(c.n, 0);
    c.pages.get_mut(&(32 * 4096)).unwrap()[4095] ^= 1;
    let mut m = Media::new(&mut c).unwrap();
    assert!(matches!(load(&mut m, &mut p, None), Err(Error::Invalid)));
}
#[test]
fn interrupted_unbind_resolves_or_stops_before_connecting() {
    let seed = seed(4097);
    for cut in 1..=6 {
        for limit in [0, 30, 800, PAGE] {
            let mut c = seed.clone();
            c.cut = cut;
            c.limit = limit;
            let mut p = [0; PAGE];
            let mut buf = vec![0; CAPACITY];
            let mut m = Media::new(&mut c).unwrap();
            let old = load(&mut m, &mut p, None).unwrap().unwrap();
            let mut radio = Task::restore(DriverMock, old.selection, old.peer).unwrap();
            let result = select(&mut m, &mut radio, 2, None, &mut buf, &mut p);
            let restored = load(&mut m, &mut p, Some(&mut buf));
            if (cut == 5 && limit != 0) || (cut == 6 && limit != PAGE) {
                assert!(matches!(result, Err(Error::Uncertain)));
                assert!(matches!(restored, Err(Error::Uncertain)));
                assert!(matches!(
                    radio.poll(0),
                    Err(atomfast_gateway::radio_task::Error::Stopped)
                ));
            } else if cut == 6 && limit == PAGE {
                assert!(result.is_ok());
                assert!(restored.unwrap().unwrap().peer.is_none());
                assert_eq!(radio.poll(0), Ok(Action::Unselected));
                assert_eq!(&buf[..4097], payload(4097, 3, None, 2));
            } else {
                assert!(result.is_err());
                assert!(restored.unwrap() == Some(old));
                let Ok(Action::Started(s)) = radio.poll(0) else {
                    panic!()
                };
                assert_eq!(s.device, B.device());
                assert_eq!(&buf[..4097], payload(4097, 2, Some(B), 2));
            }
        }
    }
}
#[test]
fn same_peer_new_type_and_network_only_edit() {
    let mut c = seed(100);
    let mut m = Media::new(&mut c).unwrap();
    let mut p = [0; PAGE];
    let mut buf = [0; 100];
    let old = load(&mut m, &mut p, None).unwrap().unwrap();
    let mut radio = Task::restore(DriverMock, old.selection, old.peer).unwrap();
    let new = Some(Peer {
        address_type: 2,
        ..B
    });
    let saved = select(&mut m, &mut radio, 2, new, &mut buf, &mut p).unwrap();
    assert!(saved.peer == new);
    assert_eq!(saved.selection.revision, 3);
    buf[99] = 7;
    let network = commit(&mut m, 3, &buf, &mut p).unwrap();
    assert!(network.peer == new);
    assert_eq!(network.selection, saved.selection);
    assert!(matches!(
        select(&mut m, &mut radio, 3, None, &mut buf, &mut p),
        Err(Error::Conflict)
    ));
    assert!(select(&mut m, &mut radio, 4, None, &mut buf, &mut p)
        .unwrap()
        .peer
        .is_none());
    assert_eq!(buf[99], 7);
}
#[test]
fn missing_selector_never_resurrects_removed_peer() {
    let mut c = seed(100);
    let mut p = [0; PAGE];
    let mut m = Media::new(&mut c).unwrap();
    commit(&mut m, 2, &payload(100, 3, None, 9), &mut p).unwrap();
    c.pages.get_mut(&(33 * 4096)).unwrap().fill(255);
    let mut m = Media::new(&mut c).unwrap();
    assert!(matches!(load(&mut m, &mut p, None), Err(Error::Uncertain)));
}
