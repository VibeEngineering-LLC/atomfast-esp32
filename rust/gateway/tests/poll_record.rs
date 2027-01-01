use atomfast_core::{
    afm::{Change, Format},
    channel::{self, Add, Channel::*, Member, Reference, Set, Source},
    raw::Timestamp,
};
use atomfast_gateway::poll::{
    record::{decode, encode, Context, Error},
    turn::{Action, Adapter, Buses, Event, Reply},
    Binding, Request,
    Sensor::{self, *},
};
use core::task::Poll;

struct Io(Option<&'static [u8]>);
impl Adapter for Io {
    fn start(&mut self, _: Request, _: u8, _: Action) -> bool {
        true
    }
    fn cancel(&mut self, _: Request) {}
    fn poll(&mut self, r: Request) -> Poll<Reply<'_>> {
        let id = (r.binding.sensor == Bmp580).then_some(42);
        Poll::Ready(match self.0.take() {
            Some(data) => Reply::Data(r, id, data),
            None => Reply::Ack(r, id),
        })
    }
}

fn context(sensor: Sensor) -> Context<'static, 'static> {
    let (identity, stream, read_us, channels): (u64, u32, u64, &'static [_]) = match sensor {
        IndoorSht45 => (0xbeef1234, 12, 10006, &[Temperature, Humidity]),
        OutdoorSht45 => (0xbeef1234, 13, 10006, &[Humidity, Temperature]),
        Scd43 => (0xf8969f073bbe, 14, 5005012, &[Co2]),
        Bmp580 => (42, 15, 50014, &[Pressure]),
    };
    Context {
        binding: Binding {
            sensor,
            identity,
            period_us: 5_000_000.try_into().unwrap(),
        },
        revision: 7,
        source: Source {
            instance: [0x42; 24],
            stream,
        },
        channels,
        dictionary_index: stream + 10,
        config_revision: 1 << 51,
        seq: 889,
        registration_order: 990,
        boot: 11,
        read_us,
        timestamp: Timestamp::Unknown,
        correction_revision: 0,
        corrections: None,
    }
}

type Steps = &'static [(u64, Option<&'static [u8]>)];
fn sample(sensor: Sensor) -> Event {
    let mut buses = Buses::new();
    let mut io = Io(None);
    let b = context(sensor).binding;
    const ID: &[u8] = &[0xbe, 0xef, 0x92, 0x12, 0x34, 0x37];
    let steps: Steps = match sensor {
        IndoorSht45 | OutdoorSht45 => {
            assert!(buses.enable_sht45(b, 7, 0, &mut io));
            &[
                (0, None),
                (2, Some(ID)),
                (4, None),
                (10005, Some(&[0x66, 0x66, 0x93, 0x99, 0x99, 0xbe])),
                (10007, None),
                (10009, Some(ID)),
            ]
        }
        Scd43 => {
            assert!(buses.enable_scd43(b, 7, 0, 1000.try_into().unwrap(), &mut io));
            &[
                (0, None),
                (1001, Some(&[0x54, 0x41, 0xe9])),
                (1003, None),
                (
                    2004,
                    Some(&[0xf8, 0x96, 0x31, 0x9f, 7, 0xc2, 0x3b, 0xbe, 0x89]),
                ),
                (2006, None),
                (5003007, None),
                (5004008, Some(&[0, 1, 0xb0])),
                (5004010, None),
                (
                    5005011,
                    Some(&[1, 0xf4, 0x33, 0x66, 0x67, 0xa2, 0x5e, 0xb9, 0x3c]),
                ),
            ]
        }
        Bmp580 => {
            assert!(buses.enable_bmp580(b, 7, 0, 0x47, 0x50, &mut io));
            &[
                (0, Some(&[0x50])),
                (2, Some(&[2])),
                (4, Some(&[0x40, 0xf0])),
                (6, Some(&[1])),
                (8, Some(&[0])),
                (10, None),
                (50011, Some(&[1])),
                (50013, Some(&[0, 0, 0, 1, 0, 96])),
            ]
        }
    };
    for &(t, data) in steps {
        buses.tick(t, &mut io);
        io.0 = data;
        if let Some(event) = buses.tick(t + 1, &mut io).into_iter().flatten().next() {
            return event;
        }
    }
    panic!()
}

#[test]
fn four_sources_round_trip_in_catalog_order() {
    let format = Format {
        afm1_r1: true,
        version: 1,
        flags: 0,
    };
    let mut page = [0; 4096];
    format.initialize(&mut page, 1, 1).unwrap();
    for (i, sensor) in [IndoorSht45, OutdoorSht45, Scd43, Bmp580]
        .into_iter()
        .enumerate()
    {
        let c = context(sensor);
        let slot = encode(&sample(sensor), &c).unwrap();
        format
            .update(&mut page, i, Change::Insert, &slot, i as u64 + 2)
            .unwrap();
        assert_eq!(format.validate(&page).unwrap().used, i as u16 + 1);
        let start = 64 + i * 192;
        let group = decode(page[start..start + 192].try_into().unwrap(), &c).unwrap();
        assert_eq!(group.source, c.source);
        assert_eq!(group.seq, 889);
        assert_eq!(slot[24], 3);
        assert_eq!(slot[64..72], c.read_us.to_le_bytes());
        assert_eq!(slot[80..88], (1u64 << 51).to_le_bytes());
        assert_eq!(slot[88..96], [0, 0, 0, 0, 0, 1, 64, 0]);
        assert_eq!(
            group.body[..8],
            [(1 << c.channels.len()) - 1, 0, 0, 0, 0, 0, 0, 0]
        );
        for (j, &channel) in c.channels.iter().enumerate() {
            assert_eq!(group.channels[j], Some(channel));
            let expected: f64 = match channel {
                Temperature => 25.,
                Humidity => 69.,
                Pressure => 98304.015625,
                Co2 => 500.,
            };
            let k = 8 + j * 16;
            assert_eq!(group.body[k..k + 8], expected.to_le_bytes());
            assert_eq!(group.body[k + 8..k + 16], expected.to_le_bytes());
        }
        assert!(slot[104 + c.channels.len() * 16..].iter().all(|&b| b == 0));
    }
}

#[test]
fn reject_wrong_bus_identity_revision_period_time_and_channel_mapping() {
    let event = sample(IndoorSht45);
    let c = context(IndoorSht45);
    for bad in [
        context(OutdoorSht45),
        Context {
            binding: Binding {
                identity: 5,
                ..c.binding
            },
            ..c
        },
        Context {
            binding: Binding {
                period_us: 1.try_into().unwrap(),
                ..c.binding
            },
            ..c
        },
        Context { revision: 8, ..c },
        Context {
            read_us: 10010,
            ..c
        },
        Context {
            dictionary_index: 0,
            ..c
        },
        Context {
            channels: &[Temperature],
            ..c
        },
        Context {
            channels: &[Temperature, Temperature],
            ..c
        },
        Context {
            channels: &[Pressure, Co2],
            ..c
        },
    ] {
        assert!(encode(&event, &bad).is_err());
    }
    let mut buses = Buses::new();
    let mut io = Io(None);
    assert!(buses.enable_sht45(c.binding, 7, 0, &mut io));
    buses.tick(0, &mut io);
    let [Some(rejected), None] = buses.tick(50001, &mut io) else {
        panic!()
    };
    assert_eq!(encode(&rejected, &c), Err(Error::Rejected));
}

#[test]
fn resolved_add_is_applied_once_and_checked_on_read() {
    let event = sample(IndoorSht45);
    let c = context(IndoorSht45);
    let key = Reference { id: 5, revision: 9 };
    let add = Add {
        source: c.source,
        channel: Temperature,
        unit: "degC",
        key,
        effective_seq: c.seq,
        decimal: "0.10000000000000001",
    };
    let members = [
        Member {
            channel: Temperature,
            reference: Some(key),
            resolved: Some(add),
        },
        Member {
            channel: Humidity,
            reference: None,
            resolved: None,
        },
    ];
    let mut ctx = Context {
        correction_revision: 1 << 42,
        ..c
    };
    assert_eq!(
        encode(&event, &ctx),
        Err(Error::Correction(channel::Error::Pending))
    );
    ctx.corrections = Some(Set {
        source: c.source,
        revision: ctx.correction_revision,
        members: &members,
    });
    let slot = encode(&event, &ctx).unwrap();
    assert_eq!(slot[112..120], 25.1f64.to_le_bytes());
    assert_eq!(slot[152..160], ctx.correction_revision.to_le_bytes());
    let group = decode(&slot, &ctx).unwrap();
    assert_eq!(group.corrections, [Some(add), None, None]);
    assert!(decode(&slot, &c).is_err());
    for i in 0..192 {
        let mut bad = slot;
        bad[i] ^= 1;
        assert!(decode(&bad, &ctx).is_err(), "byte {i}");
    }
}

#[test]
fn time_origin_and_zero_utc_are_distinct() {
    let event = sample(Scd43);
    for (i, ts) in [
        Timestamp::Unknown,
        Timestamp::Rtc(0),
        Timestamp::Ntp(-1),
        Timestamp::Browser(2),
        Timestamp::Derived(3),
    ]
    .into_iter()
    .enumerate()
    {
        let c = Context {
            timestamp: ts,
            ..context(Scd43)
        };
        let slot = encode(&event, &c).unwrap();
        assert_eq!(slot[88], u8::from(i != 0));
        assert_eq!(slot[92], i as u8);
        assert_eq!(slot[72..80], [0i64, 0, -1, 2, 3][i].to_le_bytes());
        decode(&slot, &c).unwrap();
    }
}
#[test]
fn invalid_registration_and_unresolved_catalog_cannot_be_committed() {
    let event = sample(IndoorSht45);
    let c = context(IndoorSht45);
    let slot = encode(&event, &c).unwrap();
    for bad in [
        Context {
            source: Source {
                instance: [0; 24],
                ..c.source
            },
            ..c
        },
        Context {
            source: Source {
                instance: [0xff; 24],
                ..c.source
            },
            ..c
        },
        Context {
            source: Source {
                stream: 0,
                ..c.source
            },
            ..c
        },
        Context {
            config_revision: 0,
            ..c
        },
        Context { seq: 0, ..c },
        Context {
            registration_order: 0,
            ..c
        },
        Context { boot: 0, ..c },
    ] {
        assert_eq!(encode(&event, &bad), Err(Error::Context));
        assert_eq!(decode(&slot, &bad), Err(Error::Context));
    }
    let unresolved = Context {
        correction_revision: 4,
        ..c
    };
    assert_eq!(
        decode(&slot, &unresolved),
        Err(Error::Correction(channel::Error::Pending))
    );
    let mut bad = slot;
    bad[104..112].copy_from_slice(&f64::NAN.to_le_bytes());
    assert_eq!(
        decode(&bad, &c),
        Err(Error::Correction(channel::Error::NonFinite))
    );
}
