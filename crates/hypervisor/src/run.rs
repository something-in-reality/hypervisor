//! `hypervisor run`: one guest from start to stop, and `hypervisor plan`.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hypervisor_core::config::{self, Bytes, Config, Hardware, Host};
use hypervisor_core::memory;
use hypervisor_core::plan::{self, Running, Saved, Stamp};
use hypervisor_core::protocol::{self, Power, ToGuest, ToHost};
use vz::{Connection, Machine, Screens, Serial, Start, Stopped};

use crate::clipboard::Clipboard;
use crate::console::Console;
use crate::control::{self, Request};
use crate::forward::{self, Forward, Listen};
use crate::home::{self, Home};
use crate::{Error, file, read};

/// How often the balloon's target is decided and the agent asked; a changed configuration file
/// runs the tick at once.
const TICK: Duration = Duration::from_secs(2);
/// How often the configuration file's stamp is compared.
const WATCH: Duration = Duration::from_millis(250);
/// The waits before mounting the home again after a mount timed out: the first, then every other.
const BACKOFF: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(300)];
/// How long a stop may take from SIGTERM: launchd sends SIGKILL 60 s after SIGTERM whatever the
/// job's `ExitTimeOut` (it lowers larger values to 60), and a SIGKILL cuts the guest's power.
const STOP: Duration = Duration::from_secs(50);
/// Of `STOP`, what a save is given after the sync.
const SAVE: Duration = Duration::from_secs(15);
/// Of `STOP`, what is kept after a guest that did not power off, for its sync and the forced stop.
const FORCE: Duration = Duration::from_secs(5);
/// How long the agent has to write the guest's dirty data.
const SYNC: Duration = Duration::from_secs(30);

/// The Mac's limits; `HYPERVISOR_TEST_HOST_MEMORY` replaces its memory, for the harness.
fn host() -> Host {
    let mut host = vz::host();
    if let Some(memory) = std::env::var("HYPERVISOR_TEST_HOST_MEMORY")
        .ok()
        .and_then(|text| text.parse().ok())
    {
        host.memory = memory;
    }
    host
}

/// The hardware `config` asks for; with `HYPERVISOR_TEST_NO_NETWORK` set, without its network
/// device, for booting a copy of a guest that must not reach its network.
fn hardware(config: &Config, host: &Host) -> Hardware {
    let mut hardware = config.hardware(host);
    if std::env::var_os("HYPERVISOR_TEST_NO_NETWORK").is_some() {
        hardware.mac = None;
    }
    hardware
}

/// Prints the plan of the candidate file against the running guest; fails when it is refused.
pub fn plan(path: &Path) -> Result<ExitCode, Error> {
    let (candidate, home) = read(path)?;
    let running = control::state(&candidate.control_socket());
    let peers = control::peers(&config::running(&home), &candidate.name);
    let plan = plan::plan(running.as_ref(), &candidate, &host(), &peers);
    print!("{plan}");
    Ok(if plan.refused() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

enum Event {
    /// SIGTERM or SIGINT.
    Terminate,
    Stopped(Stopped),
}

/// The agent's connection.
struct Agent {
    reader: BufReader<File>,
    writer: File,
    /// Whether the guest's clock was stepped over this connection.
    stepped: bool,
    /// The power last sent over this connection.
    power: Option<Power>,
    _connection: vz::Connection,
}

impl Agent {
    fn connect(machine: &Machine) -> std::io::Result<Agent> {
        let connection = machine.connect(protocol::PORT)?;
        for timeout in [
            rustix::net::sockopt::Timeout::Recv,
            rustix::net::sockopt::Timeout::Send,
        ] {
            rustix::net::sockopt::set_socket_timeout(&connection, timeout, Some(TICK))?;
        }
        let writer = File::from(connection.as_fd().try_clone_to_owned()?);
        Ok(Agent {
            reader: BufReader::new(writer.try_clone()?),
            writer,
            stepped: false,
            power: None,
            _connection: connection,
        })
    }

    /// Sends one message and reads its answer.
    fn ask(&mut self, message: &ToGuest) -> std::io::Result<ToHost> {
        serde_json::to_writer(&self.writer, message)?;
        self.writer.write_all(b"\n")?;
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        Ok(serde_json::from_str(&line)?)
    }

    /// Asks the guest to write its dirty data to its disks, waiting up to `wait`.
    fn sync(&mut self, wait: Duration) -> std::io::Result<ToHost> {
        rustix::net::sockopt::set_socket_timeout(
            &self.writer,
            rustix::net::sockopt::Timeout::Recv,
            Some(wait.max(Duration::from_millis(100))),
        )?;
        self.ask(&ToGuest::Sync)
    }
}

/// A running guest and what the hypervisor holds for it.
struct Guest {
    path: PathBuf,
    home: PathBuf,
    host: Host,
    machine: Arc<Machine>,
    running: Arc<Mutex<Running>>,
    /// The configuration file as last read.
    seen: Option<Stamp>,
    agent: Option<Agent>,
    /// The balloon's target as last set.
    target: u64,
    /// The loopback listener carried to the guest's SMB server.
    smb: Forward,
    /// The configuration's forwards, each with its listener or why it is not listening.
    forwards: Vec<(config::Forward, Result<Forward, String>)>,
    /// The configuration's USB disks, each attached or with why it is not.
    usb: Vec<(config::Usb, Result<vz::UsbDisk, String>)>,
    mounted: Option<Home>,
    /// The last failure to mount the home, logged once.
    refused: Option<String>,
    /// After a mount timed out, when the next may start.
    backoff: Option<Instant>,
    /// The guest session's clipboard; none outside the login session.
    clipboard: Option<Clipboard>,
    ticked: SystemTime,
    started: Instant,
    /// The guest's input devices, which the windows write into; connected once they answer.
    input: Option<Arc<Mutex<Option<Connection>>>>,
    _control: control::Control,
}

fn stamp(path: &Path) -> Option<Stamp> {
    fs::metadata(path).ok().map(|metadata| Stamp::of(&metadata))
}

/// Brings `held` to `wanted`: closes each value no longer wanted and opens each one missing. A
/// value that failed to open is tried again on the next call, and its error logged when it changes.
fn reconcile<K: PartialEq + Clone, V>(
    held: &mut Vec<(K, Result<V, String>)>,
    wanted: &[K],
    mut open: impl FnMut(&K) -> Result<V, String>,
    mut close: impl FnMut(V),
) {
    let (kept, gone) = std::mem::take(held)
        .into_iter()
        .partition(|(key, _)| wanted.contains(key));
    *held = kept;
    gone.into_iter()
        .filter_map(|(_, value)| value.ok())
        .for_each(&mut close);
    for key in wanted {
        let index = held.iter().position(|(held, _)| held == key);
        if let Some(index) = index
            && held[index].1.is_ok()
        {
            continue;
        }
        let opened = open(key);
        let logged = index.and_then(|index| held[index].1.as_ref().err());
        if let Err(message) = &opened
            && logged != Some(message)
        {
            eprintln!("{message}");
        }
        match index {
            Some(index) => held[index].1 = opened,
            None => held.push((key.clone(), opened)),
        }
    }
}

/// Starts the machine: from the saved state when it matches the hardware and the disk, else by a
/// cold boot. The saved state is removed either way.
fn start(
    config: &Config,
    hardware: &Hardware,
    reads: &OwnedFd,
    writes: &OwnedFd,
    events: &mpsc::Sender<Event>,
    screens: Option<Screens>,
) -> Result<Machine, Error> {
    let (state, record) = (config.saved_state(), config.saved_record());
    let launch = |start: Start<'_>| -> Result<Machine, Error> {
        let serial = Serial {
            input: reads.try_clone().map_err(file(&config.console_log()))?,
            output: writes.try_clone().map_err(file(&config.console_log()))?,
        };
        let events = events.clone();
        Ok(Machine::start(
            hardware,
            &config.efi_variables(),
            &config.machine_identifier(),
            serial,
            start,
            screens.clone(),
            move |stopped| drop(events.send(Event::Stopped(stopped))),
        )?)
    };
    let saved: Option<Saved> = fs::read(&record)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let valid = saved.is_some_and(|saved| {
        saved.hardware == *hardware && Some(saved.disk) == stamp(&hardware.disk)
    }) && state.exists();
    let restored = valid.then(|| launch(Start::Restore(&state)));
    let _ = fs::remove_file(&record);
    let _ = fs::remove_file(&state);
    match restored {
        Some(Ok(machine)) => {
            eprintln!("restored the saved machine state");
            Ok(machine)
        }
        Some(Err(error)) => {
            eprintln!("saved machine state not restored: {error}");
            launch(Start::Boot)
        }
        None => launch(Start::Boot),
    }
}

/// Runs the guest; with displays, its windows run on this thread and the guest on another.
pub fn run(path: &Path) -> Result<ExitCode, Error> {
    let (config, _) = read(path)?;
    if config.displays == 0 {
        return guest(path, None);
    }
    let path = path.to_owned();
    vz::display(&config.name, config.displays, move |screens| {
        guest(&path, Some(screens))
    })?
}

fn guest(path: &Path, screens: Option<Screens>) -> Result<ExitCode, Error> {
    let (config, home) = read(path)?;
    let seen = stamp(path);
    let host = host();
    if control::state(&config.control_socket()).is_some() {
        return Err(Error::Runs(config.name));
    }
    let registry = config::running(&home);
    let plan = plan::plan(
        None,
        &config,
        &host,
        &control::peers(&registry, &config.name),
    );
    if plan.refused() {
        return Err(Error::Refused(plan.to_string().trim_end().to_owned()));
    }

    // The directory, each share's directory, and the disk at its declared size.
    fs::create_dir_all(&config.directory).map_err(file(&config.directory))?;
    for share in &config.shares {
        fs::create_dir_all(&share.path).map_err(file(&share.path))?;
    }
    let disk = config.disk();
    let image = File::options()
        .write(true)
        .open(&disk)
        .map_err(file(&disk))?;
    if let Some(Bytes(size)) = config.disk_size
        && image.metadata().map_err(file(&disk))?.len() < size
    {
        image.set_len(size).map_err(file(&disk))?;
    }
    drop(image);

    // A mount the last run left.
    if config.home {
        Home {
            point: config.home_mount(&home),
            share: config.name.clone(),
        }
        .unmount();
    }

    let (console, reads, writes) =
        Console::open(&config.console_log()).map_err(file(&config.console_log()))?;
    let (sender, events) = mpsc::channel();
    let hardware = hardware(&config, &host);
    let started = Instant::now();
    let machine = Arc::new(start(
        &config,
        &hardware,
        &reads,
        &writes,
        &sender,
        screens.clone(),
    )?);
    drop((reads, writes));
    machine.set_memory(plan.memory);
    eprintln!(
        "guest `{}` runs: {} cpus, memory {}",
        config.name,
        hardware.cpus,
        Bytes(plan.memory)
    );

    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])
    .map_err(file(path))?;
    std::thread::spawn(move || {
        for _ in signals.forever() {
            let _ = sender.send(Event::Terminate);
        }
    });

    let smb = {
        let machine = machine.clone();
        forward::serve(
            Listen::Tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))),
            move || machine.connect(445),
        )
        .map_err(file(&config.directory))?
    };

    let running = Arc::new(Mutex::new(Running {
        config: config.clone(),
        hardware,
        memory: plan.memory,
    }));
    let control = {
        let (running, machine) = (running.clone(), machine.clone());
        control::serve(
            &config.control_socket(),
            &registry,
            &config.name,
            move |request, mut stream| match request {
                Request::State => {
                    let state = serde_json::to_string(&*running.lock().unwrap()).unwrap();
                    let _ = writeln!(stream, "{state}");
                }
                Request::Console => console.attach(stream),
                Request::Connect { port } => {
                    // The connection lasts until the client closes the control stream.
                    if let Ok(connection) = machine.connect(port)
                        && control::send_descriptor(&stream, connection.as_fd()).is_ok()
                    {
                        let _ = std::io::copy(&mut stream, &mut std::io::sink());
                    }
                }
            },
        )
        .map_err(file(&config.control_socket()))?
    };

    let input = screens.map(|screens| {
        let link: Arc<Mutex<Option<Connection>>> = Arc::default();
        let writer = link.clone();
        screens.on_input(move |events| {
            let bytes: Vec<u8> = events.iter().flat_map(|event| event.encode()).collect();
            let mut connection = writer.lock().unwrap();
            if let Some(open) = &*connection
                && write_all(open, &bytes).is_err()
            {
                *connection = None;
            }
        });
        link
    });
    let mut guest = Guest {
        path: path.to_owned(),
        clipboard: Clipboard::new(&home).or_else(|| {
            eprintln!("no pasteboard outside the login session: the clipboard is off");
            None
        }),
        home,
        host,
        machine,
        running,
        seen,
        agent: None,
        target: plan.memory,
        smb,
        forwards: Vec::new(),
        usb: Vec::new(),
        mounted: None,
        refused: None,
        backoff: None,
        ticked: SystemTime::now(),
        started,
        input,
        _control: control,
    };
    guest.tick();
    let mut ticked = Instant::now();
    loop {
        match events.recv_timeout(WATCH) {
            Err(RecvTimeoutError::Timeout) => {
                if ticked.elapsed() >= TICK || stamp(&guest.path) != guest.seen {
                    guest.tick();
                    ticked = Instant::now();
                }
            }
            Ok(Event::Terminate) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(guest.stop(&events));
            }
            Ok(Event::Stopped(stopped)) => {
                guest.unmount();
                return Ok(match stopped {
                    Stopped::Guest => {
                        eprintln!("the guest powered off");
                        ExitCode::SUCCESS
                    }
                    Stopped::Error(message) => {
                        eprintln!("the machine stopped: {message}");
                        ExitCode::FAILURE
                    }
                });
            }
        }
    }
}

impl Guest {
    /// Re-reads the configuration when its file changed, and applies it unless it is refused.
    fn reload(&mut self) {
        let seen = stamp(&self.path);
        if seen == self.seen {
            return;
        }
        self.seen = seen;
        let candidate = match read(&self.path) {
            Ok((candidate, _)) => candidate,
            Err(error) => return eprintln!("configuration not applied: {error}"),
        };
        let mut running = self.running.lock().unwrap();
        let peers = control::peers(&config::running(&self.home), &running.config.name);
        let plan = plan::plan(Some(&running), &candidate, &self.host, &peers);
        eprint!("{plan}");
        if plan.refused() {
            eprintln!("configuration not applied");
        } else {
            // The live properties; the rest stay as the machine runs them.
            running.config.memory = candidate.memory;
            if running.config.home != candidate.home {
                self.backoff = None;
            }
            running.config.home = candidate.home;
            running.config.forwards = candidate.forwards;
            running.config.usb = candidate.usb;
        }
    }

    /// One exchange with the agent, connecting first when there is no connection; it answers the
    /// guest's memory figures. A new connection, and a wall clock that ran ahead of the ticks as
    /// after the Mac slept, step the guest's clock; a new connection, and a change of the Mac's
    /// power, set the guest's. The guest's notifications are shown on the Mac.
    fn exchange(&mut self) -> Option<memory::GuestMemory> {
        let now = SystemTime::now();
        let slept = now
            .duration_since(self.ticked)
            .is_ok_and(|elapsed| elapsed > 5 * TICK);
        self.ticked = now;
        if self.agent.is_none() {
            self.agent = Agent::connect(&self.machine).ok();
        }
        let agent = self.agent.as_mut()?;
        let answer = (|| {
            if slept || !agent.stepped {
                let realtime_ns = now
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64;
                agent.ask(&ToGuest::Clock { realtime_ns })?;
                agent.stepped = true;
            }
            let power = vz::power();
            if agent.power != Some(power) {
                if let ToHost::Error { message } = agent.ask(&ToGuest::Power(power))? {
                    eprintln!("power not set in the guest: {message}");
                }
                agent.power = Some(power);
            }
            if let ToHost::Notifications(notifications) = agent.ask(&ToGuest::Notifications)? {
                for notification in &notifications {
                    eprintln!("notification from `{}`", notification.app);
                    // Scratch guests' notifications are logged only: the permission is the owner's.
                    if std::env::var_os("HYPERVISOR_TEST_NO_NOTIFICATIONS").is_none() {
                        vz::notify(notification);
                    }
                }
            }
            agent.ask(&ToGuest::Memory)
        })();
        match answer {
            Ok(ToHost::Memory(memory)) => Some(memory),
            Ok(_) | Err(_) => {
                self.agent = None;
                None
            }
        }
    }

    fn tick(&mut self) {
        self.reload();
        let (limit, wanted, point, forwards, usb) = {
            let mut running = self.running.lock().unwrap();
            let peers = control::peers(&config::running(&self.home), &running.config.name);
            let limit = memory::effective(
                running.config.memory.map(|Bytes(bytes)| bytes),
                running.hardware.memory,
                self.host.memory,
                &peers,
            )
            .max(memory::MINIMUM);
            if limit != running.memory {
                eprintln!("memory {} -> {}", Bytes(running.memory), Bytes(limit));
                running.memory = limit;
            }
            (
                limit,
                running.config.home.then(|| running.config.name.clone()),
                running.config.home_mount(&self.home),
                running.config.forwards.clone(),
                running.config.usb.clone(),
            )
        };
        self.forward(&forwards);
        self.attach(&usb);

        let connected = self.agent.is_some();
        let guest = self.exchange();
        if guest.is_some() && !connected {
            eprintln!(
                "the agent answered {:.1} s after the start",
                self.started.elapsed().as_secs_f32()
            );
        }
        // The target is the limit: the stock balloon keeps what it takes in the machine's
        // footprint, so taking more than the limit asks for returns nothing to the Mac.
        let target = limit;
        // Set on every tick: a target set before the guest's balloon driver is up is not kept.
        self.machine.set_memory(target);
        if target != self.target {
            eprintln!("balloon target {} -> {}", Bytes(self.target), Bytes(target));
            self.target = target;
        }
        if std::env::var_os("HYPERVISOR_TRACE").is_some() {
            eprintln!(
                "trace {:.0}s guest {guest:?} target {target}",
                self.started.elapsed().as_secs_f32()
            );
        }

        if let Some(link) = &self.input
            && link.lock().unwrap().is_none()
            && let Ok(connection) = self.machine.connect(protocol::INPUT_PORT)
        {
            eprintln!("connected the guest's input devices");
            *link.lock().unwrap() = Some(connection);
        }

        if let Some(clipboard) = &mut self.clipboard {
            clipboard.connect(&self.machine);
        }

        // The home follows the configuration, once the guest answers.
        if self.mounted.is_some() && wanted.is_none() {
            self.unmount();
        }
        // After a mount timed out, as when macOS waits for the owner to allow access to network
        // volumes, the next waits 60 s, then 5 minutes each.
        let waiting = self.backoff.is_some_and(|next| Instant::now() < next);
        if let (None, Some(share), true, Some(address), false) = (
            &self.mounted,
            wanted,
            guest.is_some(),
            self.smb.address(),
            waiting,
        ) {
            let home = Home { point, share };
            let result = home.mount(address.port());
            self.backoff = match (&result, self.backoff) {
                (Err(home::Error::TimedOut(_)), None) => Some(Instant::now() + BACKOFF[0]),
                (Err(home::Error::TimedOut(_)), Some(_)) => Some(Instant::now() + BACKOFF[1]),
                _ => None,
            };
            match result {
                Ok(()) => {
                    eprintln!("mounted the guest's home at `{}`", home.point.display());
                    self.mounted = Some(home);
                    self.refused = None;
                }
                Err(error) => {
                    let message = error.to_string();
                    if self.refused.as_ref() != Some(&message) {
                        eprintln!("{message}");
                        self.refused = Some(message);
                    }
                }
            }
        }
    }

    /// Listens for each forward in `wanted` and closes the others.
    fn forward(&mut self, wanted: &[config::Forward]) {
        let machine = &self.machine;
        reconcile(
            &mut self.forwards,
            wanted,
            |forward| {
                let (machine, port) = (machine.clone(), forward.guest);
                let listener =
                    forward::serve(Listen::Tcp(forward.listen), move || machine.connect(port))
                        .map_err(|error| format!("forward `{forward}`: {error}"))?;
                eprintln!("forward `{forward}` listens");
                Ok(listener)
            },
            drop,
        );
    }

    /// Attaches each USB disk in `wanted` and detaches the others.
    fn attach(&mut self, wanted: &[config::Usb]) {
        let machine = &self.machine;
        reconcile(
            &mut self.usb,
            wanted,
            |usb| {
                let image = usb.image.display();
                let disk = machine
                    .attach(&usb.image, usb.read_only)
                    .map_err(|error| format!("usb `{image}`: {error}"))?;
                eprintln!("attached `{image}`");
                Ok(disk)
            },
            |disk| {
                if let Err(error) = machine.detach(disk) {
                    eprintln!("{error}");
                }
            },
        );
    }

    fn unmount(&mut self) {
        if let Some(home) = self.mounted.take() {
            home.unmount();
        }
    }

    /// Writes the guest's dirty data to its disk through the agent, waiting up to `wait`, so a
    /// save that is never restored, or a forced stop, loses nothing the guest wrote before.
    fn sync(&mut self, wait: Duration) {
        let asked = Instant::now();
        let agent = self
            .agent
            .take()
            .or_else(|| Agent::connect(&self.machine).ok());
        match agent.map(|mut agent| agent.sync(wait)) {
            Some(Ok(ToHost::Done)) => {
                eprintln!("synced the guest in {:.1} s", asked.elapsed().as_secs_f64());
            }
            Some(Ok(answer)) => eprintln!("guest not synced: the agent answered `{answer:?}`"),
            Some(Err(error)) => eprintln!("guest not synced: {error}"),
            None => eprintln!("guest not synced: no agent"),
        }
    }

    /// Stops the guest within `STOP`: its home is unmounted, then its machine state is saved when
    /// the file still asks for the hardware it runs on and that hardware can be restored, and
    /// otherwise the guest is asked to power off. Only a guest that has not powered off near the
    /// end of `STOP`, or that cannot be asked, is stopped by force, and that is logged with why.
    fn stop(mut self, events: &Receiver<Event>) -> ExitCode {
        let began = Instant::now();
        let deadline = began + STOP;
        let left = |reserve: Duration| deadline.saturating_duration_since(Instant::now() + reserve);
        let answering = self.agent.is_some();
        self.unmount();
        eprintln!(
            "stopping: home unmounted after {:.1} s",
            began.elapsed().as_secs_f32()
        );
        let running = self.running.lock().unwrap().clone();
        let hardware = read(&self.path).map_or(running.hardware.clone(), |(candidate, _)| {
            hardware(&candidate, &self.host)
        });
        let (state, record) = (running.config.saved_state(), running.config.saved_record());
        let why = if hardware != running.hardware {
            Some("its hardware changes at restart")
        } else if hardware.nested_virtualization {
            Some("a machine with nested virtualization cannot be restored")
        } else {
            None
        };
        if why.is_none() {
            self.sync(left(SAVE).min(SYNC));
            match self.machine.save(&state) {
                Ok(()) => {
                    if let Err(error) = self.machine.stop() {
                        eprintln!("{error}");
                    }
                    let saved = stamp(&running.hardware.disk).map(|disk| Saved { hardware, disk });
                    let written = saved.is_some_and(|saved| {
                        fs::write(&record, serde_json::to_vec(&saved).unwrap()).is_ok()
                    });
                    eprintln!(
                        "saved the machine state{} after {:.1} s",
                        if written { "" } else { ", without its record" },
                        began.elapsed().as_secs_f32()
                    );
                    return ExitCode::SUCCESS;
                }
                Err(error) => {
                    eprintln!("machine state not saved: {error}");
                    let _ = fs::remove_file(&state);
                }
            }
        }
        eprintln!(
            "stopping: asking the guest to power off ({})",
            why.unwrap_or("its state was not saved")
        );
        let reason = match self.machine.request_stop() {
            Ok(()) => {
                while !left(FORCE).is_zero() {
                    if let Ok(Event::Stopped(_)) | Err(RecvTimeoutError::Disconnected) =
                        events.recv_timeout(left(FORCE))
                    {
                        eprintln!(
                            "the guest powered off {:.1} s after the stop began",
                            began.elapsed().as_secs_f32()
                        );
                        return ExitCode::SUCCESS;
                    }
                }
                format!(
                    "the guest did not power off within {:.0} s of the request{}",
                    began.elapsed().as_secs_f32(),
                    if answering {
                        ""
                    } else {
                        "; its agent was not answering, so it was booting, in its initrd or \
                         hung, where nothing handles the power button"
                    }
                )
            }
            Err(error) => format!("the guest could not be asked to power off: {error}"),
        };
        self.sync(left(Duration::from_secs(1)));
        eprintln!(
            "FORCED STOP of guest `{}`: {reason}. Its power is cut: what it had not written is lost",
            running.config.name
        );
        if let Err(error) = self.machine.stop() {
            eprintln!("{error}");
        }
        ExitCode::FAILURE
    }
}

/// Writes all of `bytes` to `to`.
fn write_all(to: &impl AsFd, mut bytes: &[u8]) -> rustix::io::Result<()> {
    while !bytes.is_empty() {
        let written = rustix::io::write(to, bytes)?;
        bytes = &bytes[written..];
    }
    Ok(())
}
