//! `hypervisor run`: one guest from start to stop, and `hypervisor plan`.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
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
use crate::reconcile::reconcile;
use crate::{Error, chain, file, read};

/// How often the balloon's target is decided and the agent asked; a changed configuration file
/// runs the tick at once.
const TICK: Duration = Duration::from_secs(2);
/// How often the configuration file's stamp is compared.
const WATCH: Duration = Duration::from_millis(250);
/// How long a stop may take from SIGTERM: launchd sends SIGKILL `ExitTimeOut` after SIGTERM, at
/// most 60 s (it lowers larger values to 60), and a SIGKILL cuts the guest's power.
const STOP: Duration = Duration::from_secs(50);
/// Of `STOP`, what is kept for the save after the sync.
const SAVE: Duration = Duration::from_secs(15);
/// Of `STOP`, what is kept after a save that did not finish, to log it and exit.
const EXIT: Duration = Duration::from_secs(1);
/// Of `STOP`, what is kept after a guest that did not power off, for its sync and the forced stop.
const FORCE: Duration = Duration::from_secs(5);
/// How long the agent has to write the guest's dirty data.
const SYNC: Duration = Duration::from_secs(30);

/// Prints the plan of the candidate file against the running guest; fails when it is refused.
pub fn plan(path: &Path) -> Result<ExitCode, Error> {
    let (candidate, home) = read(path)?;
    let running = control::state(&candidate.control_socket());
    let peers = control::peers(&config::running(&home), &candidate.name);
    let plan = plan::plan(running.as_ref(), &candidate, &vz::host(), &peers);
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

/// A connection to the guest's agent (`protocol`), with what was sent over it.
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
    /// The configuration file.
    path: PathBuf,
    /// The Mac user's home directory.
    home: PathBuf,
    host: Host,
    machine: Arc<Machine>,
    running: Arc<Mutex<Running>>,
    /// The configuration file as last read.
    seen: Option<Stamp>,
    agent: Option<Agent>,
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
    /// The wall clock at the last exchange with the agent.
    exchanged: SystemTime,
    started: Instant,
    /// The guest's input devices, which the windows write into; connected once they answer.
    input: Option<Arc<Mutex<Option<Connection>>>>,
    _control: control::Control,
}

fn stamp(path: &Path) -> Option<Stamp> {
    fs::metadata(path).ok().map(|metadata| Stamp::of(&metadata))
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
    // A record that is missing or does not read as one means there is no state to restore.
    let saved: Option<Saved> = fs::read(&record)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let valid = saved.is_some_and(|saved| saved.restores(hardware, stamp(&hardware.disk)))
        && state.exists();
    let restored = valid.then(|| launch(Start::Restore(&state)));
    // A state is restored once; missing files are as good as removed.
    let _ = fs::remove_file(&record);
    let _ = fs::remove_file(&state);
    match restored {
        Some(Ok(machine)) => {
            eprintln!("restored the saved machine state");
            Ok(machine)
        }
        Some(Err(error)) => {
            eprintln!("saved machine state not restored: {}", chain(&error));
            launch(Start::Boot)
        }
        None => launch(Start::Boot),
    }
}

/// Runs the guest of the file at `path` until it stops; with displays, its windows run on this
/// thread and the guest on another.
pub fn run(path: &Path) -> Result<ExitCode, Error> {
    let (config, home) = read(path)?;
    if config.displays == 0 {
        return guest(path, config, home, None);
    }
    let (path, name, displays) = (path.to_owned(), config.name.clone(), config.displays);
    vz::display(&name, displays, move |screens| {
        guest(&path, config, home, Some(screens))
    })?
}

/// Creates the guest's directory and each share's, and grows the disk to its declared size.
///
/// # Errors
///
/// A disk that does not exist is an error: the hypervisor installs no system.
fn prepare(config: &Config) -> Result<(), Error> {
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
    Ok(())
}

/// Answers `Request::Connect`: passes a connection to the guest's vsock `port` over `stream`,
/// keeps it until the client closes `stream`, and logs how it ended. The client's first line
/// names the side that ended first; no line means the client's process ended on its own. A guest
/// that does not answer closes `stream` without a descriptor.
fn carry(machine: &Machine, port: u32, stream: &UnixStream) {
    if let Ok(connection) = machine.connect(port)
        && control::send_descriptor(stream, connection.as_fd()).is_ok()
    {
        let opened = Instant::now();
        let mut reader = BufReader::new(stream);
        let mut ended = String::new();
        // An unreadable line is no line.
        let _ = reader.read_line(&mut ended);
        let _ = std::io::copy(&mut reader, &mut std::io::sink());
        eprintln!(
            "a connection to port {port} ended after {:.1} s: {}",
            opened.elapsed().as_secs_f64(),
            match ended.trim_end() {
                "" => "`hypervisor connect` ended without closing it",
                side => side,
            }
        );
    }
}

/// Starts the guest of `config`, read from the file at `path`, and runs its loop until it stops.
fn guest(
    path: &Path,
    config: Config,
    home: PathBuf,
    screens: Option<Screens>,
) -> Result<ExitCode, Error> {
    let seen = stamp(path);
    let host = vz::host();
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
        return Err(Error::Refused(plan));
    }

    prepare(&config)?;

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
    let hardware = config.hardware(&host);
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
    .map_err(Error::Signals)?;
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
        .map_err(Error::Listen)?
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
                Request::Connect { port } => carry(&machine, port, &stream),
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
        smb,
        forwards: Vec::new(),
        usb: Vec::new(),
        mounted: None,
        refused: None,
        backoff: None,
        exchanged: SystemTime::now(),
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
            Err(error) => return eprintln!("configuration not applied: {}", chain(&error)),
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

    /// Brings the guest's agent up to date and returns whether it answered, connecting first
    /// when there is no connection.
    ///
    /// The guest's clock is stepped on a new connection and when the wall clock ran ahead of the
    /// ticks, as it does while the Mac sleeps. The Mac's power is sent on a new connection and
    /// when it changes. The guest's notifications are shown on the Mac. An agent that fails any
    /// request is disconnected, and the next tick connects again.
    fn exchange(&mut self) -> bool {
        let now = SystemTime::now();
        let slept = now
            .duration_since(self.exchanged)
            .is_ok_and(|elapsed| elapsed > 5 * TICK);
        self.exchanged = now;
        if self.agent.is_none() {
            self.agent = Agent::connect(&self.machine).ok();
        }
        let Some(agent) = self.agent.as_mut() else {
            return false;
        };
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
                    vz::notify(notification);
                }
            }
            agent.ask(&ToGuest::Memory)
        })();
        let answered = matches!(answer, Ok(ToHost::Memory(_)));
        if !answered {
            self.agent = None;
        }
        answered
    }

    /// Applies the file and the peers to the running guest: the memory limit, the forwards, the
    /// USB disks, the agent's exchange, the input and clipboard connections, and the home.
    fn tick(&mut self) {
        self.reload();
        let (limit, wanted, point, forwards, usb) = {
            let mut running = self.running.lock().unwrap();
            let peers = control::peers(&config::running(&self.home), &running.config.name);
            let limit = memory::running(
                running.config.memory.map(|Bytes(bytes)| bytes),
                running.hardware.memory,
                self.host.memory,
                &peers,
            );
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
        let answered = self.exchange();
        if answered && !connected {
            eprintln!(
                "the agent answered {:.1} s after the start",
                self.started.elapsed().as_secs_f32()
            );
        }
        // The balloon's target is the limit, set on every tick: a target set before the guest's
        // balloon driver is up is not kept, and the stock balloon keeps what it takes in the
        // machine's footprint, so a lower target returns nothing to the Mac.
        self.machine.set_memory(limit);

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

        // The home follows the configuration once the guest answers, and a mount the Mac no
        // longer lists, as after the guest's smbd restarted, is mounted again, unless a mount
        // that timed out is still backing off (`home::backoff`).
        let waiting = self.backoff.is_some_and(|next| Instant::now() < next);
        let held = self.mounted.as_ref().map(Home::mounted);
        match home::step(wanted.is_some(), held, answered && !waiting) {
            home::Step::Keep => {}
            home::Step::Unmount => {
                if wanted.is_some() {
                    eprintln!(
                        "the guest's home at `{}` is no longer mounted",
                        point.display()
                    );
                }
                self.unmount();
            }
            home::Step::Mount => {
                if let (Some(share), Some(address)) = (wanted, self.smb.address()) {
                    self.mount(Home { point, share }, address.port());
                }
            }
        }
    }

    /// Mounts the guest's home through the SMB forward's `port`, logging the result, and a
    /// failure once until it changes.
    fn mount(&mut self, home: Home, port: u16) {
        let result = home.mount(port);
        self.backoff =
            home::backoff(&result, self.backoff.is_some()).map(|wait| Instant::now() + wait);
        match result {
            Ok(()) => {
                eprintln!("mounted the guest's home at `{}`", home.point.display());
                self.mounted = Some(home);
                self.refused = None;
            }
            Err(error) => {
                let message = chain(&error);
                if self.refused.as_ref() != Some(&message) {
                    eprintln!("{message}");
                    self.refused = Some(message);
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
                    .map_err(|error| format!("usb `{image}`: {}", chain(&error)))?;
                eprintln!("attached `{image}`");
                Ok(disk)
            },
            |disk| {
                if let Err(error) = machine.detach(disk) {
                    eprintln!("{}", chain(&error));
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
    /// the file still asks for the hardware it runs on and that hardware can be restored
    /// (`plan::unsaved`), and otherwise the guest is asked to power off. A guest that has not
    /// powered off near the end of `STOP`, that cannot be asked, or whose save has not finished
    /// by then, is stopped by force, and that is logged with why.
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
        // A file that no longer reads asks for nothing new: the machine's hardware stands.
        let hardware = read(&self.path).map_or(running.hardware.clone(), |(candidate, _)| {
            candidate.hardware(&self.host)
        });
        let (state, record) = (running.config.saved_state(), running.config.saved_record());
        let why = plan::unsaved(&running.hardware, &hardware);
        if why.is_none() {
            self.sync(left(SAVE).min(SYNC));
            match self.machine.save(&state, left(EXIT)) {
                Ok(()) => {
                    if let Err(error) = self.machine.stop() {
                        eprintln!("{}", chain(&error));
                    }
                    // Without its record the state is not restored, and the log says so.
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
                // The framework is still saving a paused machine, which can neither be asked to
                // power off nor synced again; the process's exit ends it. The guest was synced
                // before the save.
                Err(error @ vz::Error::TimedOut { .. }) => {
                    eprintln!(
                        "FORCED STOP of guest `{}`: its machine state was not saved within \
                         {:.0} s of the stop ({}). Its power is cut: what it wrote after the sync \
                         is lost",
                        running.config.name,
                        began.elapsed().as_secs_f32(),
                        chain(&error)
                    );
                    // The file is incomplete; without its record the next start boots.
                    let _ = fs::remove_file(&state);
                    return ExitCode::FAILURE;
                }
                Err(error) => {
                    eprintln!("machine state not saved: {}", chain(&error));
                    // Missing is as good as removed.
                    let _ = fs::remove_file(&state);
                }
            }
        }
        eprintln!(
            "stopping: asking the guest to power off ({})",
            why.map_or_else(
                || "its state was not saved".to_owned(),
                |why| why.to_string()
            )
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
            Err(error) => format!(
                "the guest could not be asked to power off: {}",
                chain(&error)
            ),
        };
        self.sync(left(Duration::from_secs(1)));
        eprintln!(
            "FORCED STOP of guest `{}`: {reason}. Its power is cut: what it had not written is lost",
            running.config.name
        );
        if let Err(error) = self.machine.stop() {
            eprintln!("{}", chain(&error));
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
