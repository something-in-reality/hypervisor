//! `hypervisor run`: one guest from start to stop, and `hypervisor plan`.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use hypervisor_core::config::{self, Bytes, Config, Hardware, Host};
use hypervisor_core::memory;
use hypervisor_core::plan::{self, Running, Stamp};
use hypervisor_core::protocol::{self, ToGuest, ToHost};
use rustix::net::sockopt::{Timeout, set_socket_timeout};
use vz::{Connection, Machine, Screens, Serial, Start, Stopped};

use crate::agent::{self, Agent};
use crate::clipboard::Clipboard;
use crate::console::Console;
use crate::control::{self, Request};
use crate::forward::{self, Forward, Listen};
use crate::home::{self, Home};
use crate::reconcile::reconcile;
use crate::stop::{self, End, Save};
use crate::{Error, chain, file, read, saved};

/// How often the balloon's target is decided and the agent asked; a changed configuration file
/// runs the tick at once.
const TICK: Duration = Duration::from_secs(2);
/// How often the configuration file's stamp is compared.
const WATCH: Duration = Duration::from_millis(250);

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

/// Connects to the guest's agent; each request then waits at most `TICK` to be sent and for its
/// answer.
fn connect(machine: &Machine) -> io::Result<Agent<Connection>> {
    let connection = machine.connect(protocol::PORT)?;
    for timeout in [Timeout::Recv, Timeout::Send] {
        set_socket_timeout(&connection, timeout, Some(TICK))?;
    }
    Ok(Agent::new(connection))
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
    agent: Option<Agent<Connection>>,
    /// The loopback listener carried to the guest's SMB server.
    smb: Forward,
    /// The configuration's forwards, each with its listener or why it is not listening.
    forwards: Vec<(config::Forward, Result<Forward, String>)>,
    /// The configuration's USB disks, each attached or with why it is not.
    usb: Vec<(config::Usb, Result<vz::UsbDisk, String>)>,
    mount: home::Mount,
    /// The guest session's clipboard; none outside the login session.
    clipboard: Option<Clipboard>,
    /// The wall clock at the last exchange with the agent.
    exchanged: SystemTime,
    started: Instant,
    /// The guest's input devices, which the windows write into; connected once they answer.
    input: Option<Arc<Mutex<Option<Connection>>>>,
    _control: control::Control,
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
    let state = config.saved_state();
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
    let restored = saved::restorable(config, hardware).then(|| launch(Start::Restore(&state)));
    // A state is restored once.
    saved::discard(config);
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
    let seen = Stamp::of(path);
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
            if let Some(open) = connection.as_mut()
                && open.write_all(&bytes).is_err()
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
        mount: home::Mount::default(),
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
                if ticked.elapsed() >= TICK || Stamp::of(&guest.path) != guest.seen {
                    guest.tick();
                    ticked = Instant::now();
                }
            }
            Ok(Event::Terminate) | Err(RecvTimeoutError::Disconnected) => {
                return Ok(guest.stop(&events));
            }
            Ok(Event::Stopped(stopped)) => {
                guest.mount.unmount();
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
        let seen = Stamp::of(&self.path);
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
            running.apply(&candidate);
        }
    }

    /// Brings the guest's agent up to date (`Agent::exchange`) and returns whether it answered,
    /// connecting first when there is no connection. The guest's notifications are shown on the
    /// Mac. An agent that fails a request is disconnected, and the next tick connects again.
    fn exchange(&mut self) -> bool {
        let now = SystemTime::now();
        let slept = agent::slept(self.exchanged, now, TICK);
        self.exchanged = now;
        if self.agent.is_none() {
            self.agent = connect(&self.machine).ok();
        }
        let Some(agent) = self.agent.as_mut() else {
            return false;
        };
        match agent.exchange(now, slept, vz::power()) {
            Ok(notifications) => {
                for notification in &notifications {
                    eprintln!("notification from `{}`", notification.app);
                    vz::notify(notification);
                }
                true
            }
            // Whatever failed, the connection is of no further use.
            Err(_) => {
                self.agent = None;
                false
            }
        }
    }

    /// Applies the file and the peers to the running guest: the memory limit, the forwards, the
    /// USB disks, the agent's exchange, the input and clipboard connections, and the home.
    fn tick(&mut self) {
        self.reload();
        let (limit, wanted, forwards, usb) = {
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
                running.config.home.then(|| Home {
                    point: running.config.home_mount(&self.home),
                    share: running.config.name.clone(),
                }),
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

        let port = self.smb.address().map(|address| address.port());
        self.mount.tick(wanted, answered, port);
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

    /// Writes the guest's dirty data to its disk through the agent, waiting up to `wait`, so a
    /// save that is never restored, or a forced stop, loses nothing the guest wrote before.
    fn sync(&mut self, wait: Duration) {
        let asked = Instant::now();
        let agent = self.agent.take().or_else(|| connect(&self.machine).ok());
        let answer = agent.map(|mut agent| {
            let wait = wait.max(Duration::from_millis(100));
            set_socket_timeout(agent.stream(), Timeout::Recv, Some(wait))?;
            agent.ask(&ToGuest::Sync)
        });
        match answer {
            Some(Ok(ToHost::Done)) => {
                eprintln!("synced the guest in {:.1} s", asked.elapsed().as_secs_f64());
            }
            Some(Ok(answer)) => eprintln!("guest not synced: the agent answered `{answer:?}`"),
            Some(Err(error)) => eprintln!("guest not synced: {error}"),
            None => eprintln!("guest not synced: no agent"),
        }
    }

    /// Stops the guest (`stop::stop`): its home is unmounted, then its machine state is saved
    /// when the file still asks for the hardware it runs on and that hardware can be restored
    /// (`plan::unsaved`), and otherwise the guest is asked to power off.
    fn stop(mut self, events: &Receiver<Event>) -> ExitCode {
        let began = Instant::now();
        let answering = self.agent.is_some();
        self.mount.unmount();
        eprintln!(
            "stopping: home unmounted after {:.1} s",
            began.elapsed().as_secs_f32()
        );
        let running = self.running.lock().unwrap().clone();
        // A file that no longer reads asks for nothing new: the machine's hardware stands.
        let asked = read(&self.path).map_or(running.hardware.clone(), |(candidate, _)| {
            candidate.hardware(&self.host)
        });
        let unsaved = plan::unsaved(&running.hardware, &asked);
        let name = running.config.name.clone();
        let mut stopping = Stopping {
            guest: self,
            events,
            began,
            running,
        };
        match stop::stop(&mut stopping, &name, unsaved, answering) {
            End::Saved | End::PoweredOff => ExitCode::SUCCESS,
            End::Forced => ExitCode::FAILURE,
        }
    }
}

/// A guest during its stop.
struct Stopping<'a> {
    guest: Guest,
    events: &'a Receiver<Event>,
    began: Instant,
    /// The configuration and the hardware the machine runs.
    running: Running,
}

impl stop::Guest for Stopping<'_> {
    fn elapsed(&self) -> Duration {
        self.began.elapsed()
    }

    fn sync(&mut self, wait: Duration) {
        self.guest.sync(wait);
    }

    /// The state is written beside the disk and then its record (`saved`); a state that was not
    /// saved whole is removed.
    fn save(&mut self, limit: Duration) -> Result<(), Save> {
        let Running {
            config, hardware, ..
        } = &self.running;
        let machine = &self.guest.machine;
        match machine.save(&config.saved_state(), limit) {
            Ok(()) => {
                if let Err(error) = machine.stop() {
                    eprintln!("{}", chain(&error));
                }
                if let Err(error) = saved::record(config, hardware) {
                    eprintln!("the saved state has no record, so the next start boots: {error}");
                }
                Ok(())
            }
            Err(error) => {
                saved::discard(config);
                let cause = chain(&error);
                Err(match error {
                    vz::Error::TimedOut { .. } => Save::Unfinished(cause),
                    _ => Save::Failed(cause),
                })
            }
        }
    }

    fn power_off(&mut self) -> Result<(), String> {
        self.guest
            .machine
            .request_stop()
            .map_err(|error| chain(&error))
    }

    fn powered_off(&mut self, wait: Duration) -> bool {
        matches!(
            self.events.recv_timeout(wait),
            Ok(Event::Stopped(_)) | Err(RecvTimeoutError::Disconnected)
        )
    }

    fn cut(&mut self) {
        if let Err(error) = self.guest.machine.stop() {
            eprintln!("{}", chain(&error));
        }
    }
}
