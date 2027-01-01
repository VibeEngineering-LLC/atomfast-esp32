//! Board service turn. The application owns all buffers, the monotonic
//! clock, the catalog route and the decision to drain before a restart.
use crate::supervisor::{Activity, LOCATION};
use crate::{
    afm_store::Descriptor,
    http::System,
    idf_flash::Chip,
    idf_gatt::radio::Radio,
    idf_scan::Gap,
    idf_wifi::Wifi,
    media::Flash,
    network::{Credentials, Station},
    radio_task::Driver,
    runtime::{Buffer, Cycle, CycleError, LocalProfile, Running},
    settings,
    transport::{Buffers, Server},
    wifi_record::{self, Change, Saved},
};
use atomfast_core::afm::Page;
use std::io;
#[path = "idf_wait.rs"]
mod wait;
#[path = "idf_ntp.rs"]
mod ntp;
#[cfg(not(feature = "f1-local"))]
#[path = "idf_probe.rs"]
mod probe;
pub type Owner<'a> = Running<'a, Radio, Gap, Chip>;
type Storage = <Chip as Flash>::Error;
pub enum NetworkError {
    Wifi(i32),
    Clock,
    Settings(settings::Error<Storage>),
    Http(io::ErrorKind),
}
pub struct Network<'a> {
    wifi: Wifi,
    clock: ntp::Service,
    #[cfg(not(feature = "f1-local"))]
    probe: probe::Service<'a>,
    server: Server<'a>,
    #[cfg(feature = "f1")]
    protected_station: bool,
    pending: Option<Station<'a>>,
    next_poll: u64,
    connected: bool,
    setup: bool,
    closing: bool,
}
impl<'a> Network<'a> {
    #[cfg(feature = "f1-local")]
    pub fn short_turn(&self) -> bool {
        self.server.short_turn()
    }

    /// # Safety
    /// Call only once after exclusive board restore. The SDK preconditions
    /// of Wifi::start apply. Supply fresh random bytes and private credentials.
    pub unsafe fn start(
        now: u64,
        owner: &mut Owner<'_>,
        boot_settings: &'a mut [u8],
        page: &mut Page,
        ap: Credentials<'_>,
        buffers: &'a mut Buffers,
        basic: &'a str,
        nonce: [u8; 16],
        #[cfg(not(feature = "f1-local"))]
        delivery: crate::afm_store::batch::BootBuffers<'a>,
        #[cfg(not(feature = "f1-local"))]
        manifests: &'a mut [[u8; 1024]; 2],
        #[cfg(not(feature = "f1-local"))]
        losses: &'a mut [[u8; 2944]; 2],
    ) -> Result<Self, NetworkError> {
        let saved = owner
            .station(boot_settings, page)
            .map_err(NetworkError::Settings)?;
        let (station, pending) = match saved {
            Saved::Empty => (None, None),
            Saved::Verified(s) => (Some(s), None),
            Saved::Pending(s) => (Some(s.duplicate()), Some(s)),
        };
        // Reject invalid access policy before touching Wi-Fi. Opening the
        // HTTP socket can then fail and recover without reinitializing Wi-Fi.
        let server =
            Server::board(buffers, basic, nonce).map_err(|e| NetworkError::Http(e.kind()))?;
        // SAFETY: boot owner guarantees single initialization and no other Wi-Fi user.
        #[cfg(feature = "f1")]
        let protected_station = station.as_ref().is_some_and(|s| s.passphrase_len() != 0);
        let wifi = unsafe { Wifi::start(now, station, ap) }.map_err(NetworkError::Wifi)?;
        Ok(Self {
            wifi,
            clock: ntp::Service::new(),
            #[cfg(not(feature = "f1-local"))]
            probe: probe::Service::new(delivery, manifests, losses),
            server,
            #[cfg(feature = "f1")]
            protected_station,
            pending,
            next_poll: now,
            connected: false,
            setup: false,
            closing: false,
        })
    }
    #[cfg(feature = "f1")]
    pub fn attach_observer(&mut self, tx: &'a mut [u8; crate::f1_observer::TX_BYTES]) {
        // Wifi::start installs the WPA2 threshold only for a nonempty
        // credential. A station change requires a reboot and fresh policy.
        self.server.attach_observer(tx, self.protected_station)
    }
    pub fn restart_due(&self, now: u64) -> bool {
        self.server.restart_due(now)
    }
    fn turn(
        &mut self,
        now: u64,
        owner: &mut Owner<'_>,
        mut system: System,
        descriptor: &mut Descriptor,
        statuses: &mut Page,
        records: u32,
        scratch: &mut [u8],
        page: &mut Page,
    ) -> Result<(), NetworkError> {
        if now >= self.next_poll {
            self.next_poll = now.saturating_add(250_000);
            match self.wifi.poll(now) {
                Ok(state) => {
                    state.apply(&mut self.server, &mut system);
                    if self.clock.link(state.station, now) {
                        #[cfg(not(feature = "f1-local"))]
                        self.probe.stop_for_clock_change();
                        let mut wall = owner.wall();
                        wall.network(false, None);
                        owner
                            .install_wall(wall, descriptor, page)
                            .map_err(|_| NetworkError::Clock)?;
                    }
                    self.connected = system.wifi_connected;
                    self.setup = system.setup_active;
                    self.closing = system.setup_closing;
                }
                Err(e) => {
                    #[cfg(not(feature = "f1-local"))]
                    self.probe.cancel(owner, descriptor, page);
                    self.server.update_interfaces(None, None);
                    self.clock.link(None, now);
                    let mut wall = owner.wall();
                    wall.network(false, None);
                    owner
                        .install_wall(wall, descriptor, page)
                        .map_err(|_| NetworkError::Clock)?;
                    self.connected = false;
                    self.setup = false;
                    self.closing = false;
                    return Err(NetworkError::Wifi(e));
                }
            }
            if self.connected && !self.server.restarting() {
                if let Some(s) = self.pending.as_ref() {
                    match owner.change_station(Change::Confirm(s.duplicate()), scratch, page) {
                        Ok(_) => self.pending = None,
                        Err(settings::Error::Conflict) => (),
                        Err(e) => {
                            self.pending = None;
                            return Err(NetworkError::Settings(e));
                        }
                    }
                }
            }
        }
        #[cfg(not(feature = "f1-local"))]
        if self.connected && !self.server.restarting() {
            let _delivery = LOCATION.enter(Activity::Delivery);
            self.probe
                .turn(&self.clock, now, owner, scratch, page, descriptor);
        } else {
            self.probe.cancel(owner, descriptor, page);
        }
        system.wifi_connected = self.connected;
        system.setup_active = self.setup;
        system.setup_closing = self.closing;
        system.boot_count = owner.boot();
        let http = LOCATION.enter(Activity::Http);
        let result = self
            .server
            .turn(
                now, owner, system, descriptor, statuses, records, scratch, page,
            )
            .map_err(|e| NetworkError::Http(e.kind()));
        drop(http);
        #[cfg(not(feature = "f1-local"))]
        if self.server.restarting() {
            self.probe.cancel(owner, descriptor, page);
        } else {
            self.probe.invalidate_if_changed(owner, descriptor, page);
        }
        result
    }
}
pub struct Work<'a> {
    pub scratch: &'a mut [u8; settings::CAPACITY],
    pub descriptor: &'a mut Descriptor,
    pub statuses: &'a mut Page,
    pub page: &'a mut Page,
}
pub struct Outcome {
    pub acquisition: Cycle,
    pub network: Result<(), NetworkError>,
    pub restart_requested: bool,
}
pub fn turn(
    now: u64,
    owner: &mut Owner<'_>,
    mut network: Option<&mut Network<'_>>,
    system: System,
    records: u32,
    route: LocalProfile,
    work: &mut Work<'_>,
) -> Result<Outcome, CycleError<<Radio as Driver>::Error, Storage>> {
    if let Some(net) = network.as_mut() {
        let _clock = LOCATION.enter(Activity::Clock);
        let mut wall = owner.wall();
        net.clock.apply(now, &mut wall);
        if wall != owner.wall() {
            #[cfg(not(feature = "f1-local"))]
            net.probe.stop_for_clock_change();
            owner
                .install_wall(wall, work.descriptor, work.page)
                .map_err(CycleError::Storage)?;
        }
    }
    let settings = if owner.active().is_some() {
        Buffer::Scratch(work.scratch)
    } else {
        let initial = &mut work.scratch[..wifi_record::END];
        initial.copy_from_slice(&wifi_record::initial());
        Buffer::Initial(initial)
    };
    let local = LOCATION.enter(Activity::Local);
    let acquisition = owner.local_cycle(
        now,
        settings,
        route,
        work.descriptor,
        work.statuses,
        work.page,
    )?;
    drop(local);
    // All synchronous journal work for this acquisition turn has returned.
    // This heartbeat says nothing about the durability of a particular row.
    crate::supervisor::PROGRESS.advance(crate::supervisor::Unit::Storage);
    let (network, restart_requested, ready) = if let Some(net) = network {
        let _wifi = LOCATION.enter(Activity::Wifi);
        let previous = net.server.listener_rebuilds();
        let result = net.turn(
            now,
            owner,
            system,
            work.descriptor,
            work.statuses,
            records,
            work.scratch,
            work.page,
        );
        let attempts = net.server.listener_rebuilds();
        if attempts != previous {
            std::eprintln!("M1 HTTP listener recovery attempt={attempts} at_us={now}");
        }
        (result, net.restart_due(now), net.server.control_ready())
    } else {
        (Ok(()), false, true)
    };
    // A broken accept loop is not ready even when network turns return.
    if ready {
        crate::supervisor::PROGRESS.advance(crate::supervisor::Unit::Control);
    }
    Ok(Outcome {
        acquisition,
        network,
        restart_requested,
    })
}
