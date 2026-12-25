//! The app's process: one guest, from its first boot until it is off.
//!
//! AppKit has the main thread. The guest's thread boots a machine, waits for one [`Event`], stops
//! the machine, and boots the next or ends. The displays, the console and the control socket stay
//! through every boot.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use hypervisor_core::chain;
use hypervisor_core::config::{Bytes, Config, Hardware};
use hypervisor_core::log;
use hypervisor_core::protocol::{self, ToGuest};
use rustix::net::sockopt::{Timeout, set_socket_timeout};
use rustix::process::{Resource, getrlimit, setrlimit};
use vz::{App, Connection, Gpu, Machine, Screens, Serial, Stopped};

use crate::agent::{self, Agent};
use crate::console::Console;
use crate::control::{self, Request, State};
use crate::session::Session;
use crate::store::{Guest, Store};
use crate::{Error, command, file, report, room};

/// How often the links to the guest and the room for its disk are looked after.
const TICK: Duration = Duration::from_secs(2);
/// How often the links are looked after while the guest starts, until it has taken them.
const STARTING: Duration = Duration::from_millis(250);
/// How long a guest is taken to start, at most.
const STARTS: Duration = Duration::from_secs(60);
/// How long the guest has to power off before its power is cut.
const POWERS_OFF: Duration = Duration::from_secs(45);
/// How long the guest has for its last sync before that.
const SYNCS: Duration = Duration::from_secs(10);
/// How often the power button is pressed meanwhile: a guest that boots does not see it at first.
const PRESS: Duration = Duration::from_secs(5);
/// The most open descriptors that macOS grants a process: `OPEN_MAX` in setrlimit(2).
const DESCRIPTORS: u64 = 10240;

enum Event {
    /// The app is asked to quit.
    Quit,
    /// The machine of boot `.0` stopped by itself.
    Stopped(u32, Stopped),
    /// The guest restarts itself: its firmware runs again.
    Restarted,
}

/// Runs the app for the guest `name`, or for the guest that ran last with its display open, until
/// the guest is off. The process ends in here once the app has started.
pub fn run(store: &Store, name: Option<&str>) -> Result<(), Error> {
    let shown = name.is_none();
    let guest = match name {
        Some(name) => store.guest(name),
        None => store
            .last()
            .ok_or_else(|| Error::NoGuest(store.directory.clone())),
    };
    let alert = |error: &Error| {
        if shown {
            vz::alert(&chain(error));
        }
    };
    let guest = guest.inspect_err(alert)?;
    log(&guest)?;
    // Another process runs the guest, or ends, and then this one follows it.
    let _claim = loop {
        if let Some(claim) = guest.claim()? {
            break claim;
        }
        if control::state(&guest.socket()).is_some() {
            return match shown {
                true => command::show(&guest),
                false => Ok(()),
            };
        }
        thread::sleep(Duration::from_millis(50));
    };
    log!("{}", command::BEGINS);
    raise_descriptors();
    let (events, received) = mpsc::channel();
    let app = App {
        guest: guest.name.clone(),
        guests: {
            let store = store.clone();
            let runs = |guest: &Guest| control::state(&guest.socket()).is_some();
            let listed = move |guest: Guest| (guest.name.clone(), runs(&guest));
            Box::new(move || store.guests().into_iter().map(listed).collect())
        },
        show: {
            let store = store.clone();
            Box::new(move |name| show(&store, name))
        },
        quit: {
            let events = events.clone();
            Box::new(move || drop(events.send(Event::Quit)))
        },
    };
    let mut signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ])
    .expect("handlers of SIGTERM and SIGINT");
    thread::spawn(move || signals.forever().for_each(|_| vz::quit()));
    let home = store.home.clone();
    vz::run(app, move |screens| {
        if shown {
            open(&screens);
        }
        let session = Session::new(&home, {
            let screens = screens.clone();
            move |outputs| screens.lay_out(outputs)
        });
        let running = Running::new(guest, screens.clone(), events, received);
        if let Err(error) = running.and_then(|running| running.run(session)) {
            tell(screens.any_open(), &error);
        }
    })
}

/// Whether another process has locked the guest's disk, as Virtualization does while a machine runs.
fn in_use(guest: &Guest) -> bool {
    let locked = File::open(guest.disk()).map(|disk| disk.try_lock());
    matches!(locked, Ok(Err(TryLockError::WouldBlock)))
}

/// Logs `error`, and shows it to a user who looks at the app.
fn tell(looking: bool, error: &Error) {
    report(error);
    if looking {
        vz::alert(&chain(error));
    }
}

/// Shows the guest `name`, which another process runs or which is off, from the app's menu.
fn show(store: &Store, name: &str) {
    let guest = store.guest(name);
    thread::spawn(move || {
        if let Err(error) = guest.and_then(|guest| command::show(&guest)) {
            tell(true, &error);
        }
    });
}

fn open(screens: &Screens) {
    if let Err(error) = screens.open() {
        log!("{error}");
    }
}

/// Appends what the process writes to the guest's log.
fn log(guest: &Guest) -> Result<(), Error> {
    let path = guest.log();
    let log = OpenOptions::new().create(true).append(true).open(&path);
    let log = log.map_err(file(&path))?;
    rustix::stdio::dup2_stdout(&log)
        .and_then(|()| rustix::stdio::dup2_stderr(&log))
        .map_err(|error| file(&path)(error.into()))
}

/// Raises the limit on open descriptors, which is 256 at first. The GPU device holds one for each
/// blob of memory that a guest's Vulkan driver maps or shares, as does the renderer's process.
fn raise_descriptors() {
    let mut limit = getrlimit(Resource::Nofile);
    let most = limit
        .maximum
        .map_or(DESCRIPTORS, |maximum| maximum.min(DESCRIPTORS));
    if limit.current.is_some_and(|current| current < most) {
        limit.current = Some(most);
        if let Err(error) = setrlimit(Resource::Nofile, limit) {
            log!("no more than the default open descriptors: {error}");
        }
    }
}

/// What stays through every boot.
struct Running {
    guest: Guest,
    screens: Screens,
    console: Arc<Console>,
    gpu: Gpu,
    /// When the last machine was started.
    started: Arc<Mutex<Option<SystemTime>>>,
    /// Where the displays' keyboard and pointer events go.
    input: Arc<Mutex<Option<Connection>>>,
    events: Sender<Event>,
    received: Receiver<Event>,
}

impl Running {
    fn new(
        guest: Guest,
        screens: Screens,
        events: Sender<Event>,
        received: Receiver<Event>,
    ) -> Result<Running, Error> {
        let started = Arc::new(Mutex::new(None));
        let log = guest.console_log();
        let console = Arc::new(Console::open(&log).map_err(file(&log))?);
        serve(&guest, &screens, &console, &started)?;
        let input: Arc<Mutex<Option<Connection>>> = Arc::default();
        let to = Arc::clone(&input);
        screens.on_input(move |events| {
            let bytes: Vec<u8> = events.iter().flat_map(|event| event.encode()).collect();
            let mut connection = to.lock().unwrap();
            if let Some(open) = connection.as_mut()
                && open.write_all(&bytes).is_err()
            {
                *connection = None;
            }
        });
        let gpu = {
            let events = events.clone();
            Gpu::new(&screens, move || drop(events.send(Event::Restarted)))?
        };
        Ok(Running {
            guest,
            screens,
            console,
            gpu,
            started,
            input,
            events,
            received,
        })
    }

    /// Boots the guest until it is off or the app is to quit.
    fn run(self, mut session: Session) -> Result<(), Error> {
        for boot in 0.. {
            let machine = self.start(boot)?;
            let again = thread::scope(|scope| {
                let (running, over) = mpsc::channel::<()>();
                let mut links = Links {
                    machine: &machine,
                    agent: None,
                    input: &self.input,
                    session: &mut session,
                    started: Instant::now(),
                    ticked: SystemTime::now(),
                };
                scope.spawn(move || {
                    loop {
                        links.tick();
                        if over.recv_timeout(links.wait()) != Err(RecvTimeoutError::Timeout) {
                            break;
                        }
                    }
                });
                let again = self.ended(&machine, boot);
                drop(running);
                again
            })?;
            *self.input.lock().unwrap() = None;
            drop(machine);
            // What is left of the last boot means nothing to the next, but for a quit.
            let quit = self.received.try_iter().any(|e| matches!(e, Event::Quit));
            if quit || !again {
                break;
            }
            self.gpu.clear()?;
        }
        Ok(())
    }

    /// Reads the guest's file and boots a machine.
    fn start(&self, boot: u32) -> Result<Machine, Error> {
        let (config, hardware) = command::read(&self.guest, &vz::host())?;
        for key in &config.unknown {
            log!("`config.toml`: no such key as `{key}`");
        }
        self.grow(&config)?;
        let log = self.guest.console_log();
        let (input, output) = self.console.guest().map_err(file(&log))?;
        let events = self.events.clone();
        let files = vz::Files {
            disk: self.guest.disk(),
            efi_variables: self.guest.efi_variables(),
            machine_identifier: self.guest.machine_identifier(),
        };
        let machine = Machine::start(
            &hardware,
            &files,
            Serial { input, output },
            &self.gpu,
            move |stopped| drop(events.send(Event::Stopped(boot, stopped))),
        )
        .map_err(|error| match in_use(&self.guest) {
            true => Error::InUse(self.guest.disk()),
            false => error.into(),
        })?;
        *self.started.lock().unwrap() = Some(SystemTime::now());
        let Hardware { cpus, memory, .. } = hardware;
        let name = &self.guest.name;
        log!("guest `{name}` runs: {cpus} cpus, {}", Bytes(memory));
        Ok(machine)
    }

    /// Grows the disk to the size that the file states.
    fn grow(&self, config: &Config) -> Result<(), Error> {
        let path = self.guest.disk();
        let Some(Bytes(size)) = config.disk_size else {
            return Ok(());
        };
        let disk = File::options().write(true).open(&path);
        disk.and_then(|disk| match disk.metadata()?.len() < size {
            true => disk.set_len(size),
            false => Ok(()),
        })
        .map_err(file(&path))
    }

    /// Waits until the machine of `boot` has stopped, and pauses it while its disk has no room to grow.
    /// Returns whether the guest boots again.
    fn ended(&self, machine: &Machine, boot: u32) -> Result<bool, Error> {
        let started = Instant::now();
        let mut paused = false;
        loop {
            match self.received.recv_timeout(TICK) {
                Err(RecvTimeoutError::Timeout) => {
                    let _ = self.guest.bound_logs();
                    let enough = room::enough(&self.guest.disk(), paused).unwrap_or(true);
                    if enough == paused {
                        paused = self.pause(machine, !enough);
                    }
                }
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    if paused {
                        self.pause(machine, false);
                    }
                    self.power_off(machine, boot);
                    return Ok(false);
                }
                Ok(Event::Restarted) => {
                    log!("the guest restarts");
                    cut(machine);
                    return Ok(true);
                }
                Ok(Event::Stopped(of, stopped)) if of == boot => {
                    return match stopped {
                        Stopped::Guest => match started.elapsed() {
                            after if after < command::BOOTS => Err(Error::Unbooted {
                                after: after.as_secs_f32(),
                            }),
                            _ => {
                                log!("the guest powered off");
                                Ok(false)
                            }
                        },
                        Stopped::Error(error) => Err(Error::Failed(error)),
                    };
                }
                Ok(Event::Stopped(..)) => {}
            }
        }
    }

    /// Pauses the machine for want of room on the Mac's disk, or resumes it. Returns whether it is paused.
    fn pause(&self, machine: &Machine, paused: bool) -> bool {
        let done = match paused {
            true => machine.pause(),
            false => machine.resume(),
        };
        if let Err(error) = done {
            log!("{}", chain(&error));
            return !paused;
        }
        match paused {
            true => tell(self.screens.any_open(), &Error::Full(room::ENOUGH)),
            false => log!("the guest goes on"),
        }
        paused
    }

    /// Powers the guest off, by force after [`POWERS_OFF`].
    fn power_off(&self, machine: &Machine, boot: u32) {
        let began = Instant::now();
        while began.elapsed() < POWERS_OFF {
            log!("asking the guest to power off");
            if let Err(error) = machine.request_stop() {
                log!("{}", chain(&error));
            }
            let pressed = Instant::now();
            while let Some(wait) = PRESS.checked_sub(pressed.elapsed()) {
                match self.received.recv_timeout(wait) {
                    Ok(Event::Stopped(of, _)) if of == boot => {
                        let took = began.elapsed().as_secs_f32();
                        log!("the guest powered off in {took:.1} s");
                        return;
                    }
                    Ok(Event::Restarted) => return cut(machine),
                    Ok(_) | Err(_) => {}
                }
            }
        }
        let (synced, sync) = mpsc::channel();
        if let Ok(mut agent) = connect(machine, SYNCS) {
            thread::spawn(move || synced.send(agent.ask(&ToGuest::Sync)));
        }
        let sync = sync.recv_timeout(SYNCS);
        log!("the guest does not power off: its power is cut; its last sync: {sync:?}");
        cut(machine);
    }
}

fn cut(machine: &Machine) {
    if let Err(error) = machine.stop() {
        log!("{}", chain(&error));
    }
}

/// Answers the command (`control`).
fn serve(
    guest: &Guest,
    screens: &Screens,
    console: &Arc<Console>,
    started: &Arc<Mutex<Option<SystemTime>>>,
) -> Result<(), Error> {
    let (screens, console, started) = (screens.clone(), console.clone(), started.clone());
    let handle = move |request, mut stream: UnixStream| match request {
        Request::State => {
            let started = *started.lock().unwrap();
            control::answer(&stream, &State { started });
        }
        Request::Show => {
            let shown = screens.show().map_err(|error| error.to_string());
            control::answer(&stream, &shown);
        }
        Request::Display => {
            let opened = screens.open().map_err(|error| error.to_string());
            control::answer(&stream, &opened);
        }
        Request::Close(index) => {
            let closed = screens.close(index).then_some(());
            let closed = closed.ok_or_else(|| format!("display {index} is not open"));
            control::answer(&stream, &closed);
        }
        Request::Stop => {
            vz::quit();
            // The stream is held until the process ends or the client goes.
            let _ = io::copy(&mut stream, &mut io::sink());
        }
        Request::Console => console.attach(stream),
        Request::Input => protocol::batches(stream)
            .map_while(Result::ok)
            .for_each(|events| screens.input(&events)),
    };
    let socket = guest.socket();
    control::serve(&socket, handle).map_err(file(&socket))
}

/// The connections to the guest's agents during one boot. A tick makes again those that ended.
struct Links<'a> {
    machine: &'a Machine,
    agent: Option<Agent<Connection>>,
    input: &'a Mutex<Option<Connection>>,
    session: &'a mut Session,
    started: Instant,
    ticked: SystemTime,
}

impl Links<'_> {
    /// How long to wait until the next tick.
    fn wait(&self) -> Duration {
        let taken = self.agent.is_some() && self.input.lock().unwrap().is_some();
        match taken || self.started.elapsed() > STARTS {
            true => TICK,
            false => STARTING,
        }
    }

    fn tick(&mut self) {
        let now = SystemTime::now();
        let slept = agent::slept(self.ticked, now, TICK);
        self.ticked = now;
        let new = self.agent.is_none();
        if new {
            self.agent = connect(self.machine, TICK).ok();
        }
        if let Some(agent) = &mut self.agent {
            let clock = (new || slept).then(SystemTime::now);
            match agent.update(clock, vz::power()) {
                Ok(()) if new => {
                    let after = self.started.elapsed().as_secs_f32();
                    log!("the agent answered {after:.1} s after the start");
                }
                Ok(()) => {}
                Err(_) => self.agent = None,
            }
        }
        if self.input.lock().unwrap().is_none()
            && let Ok(connection) = dial(self.machine, protocol::INPUT_PORT, TICK)
        {
            log!("connected the guest's input devices");
            *self.input.lock().unwrap() = Some(connection);
        }
        self.session.connect(self.machine);
    }
}

/// Connects to the guest's agent, which then has `limit` for each answer.
fn connect(machine: &Machine, limit: Duration) -> io::Result<Agent<Connection>> {
    dial(machine, protocol::PORT, limit).map(Agent::new)
}

/// Connects to `port` of the guest, which ends the connection if it lets a read or a write wait for `limit`.
fn dial(machine: &Machine, port: u32, limit: Duration) -> io::Result<Connection> {
    let connection = machine.connect(port)?;
    for timeout in [Timeout::Recv, Timeout::Send] {
        set_socket_timeout(&connection, timeout, Some(limit))?;
    }
    Ok(connection)
}
