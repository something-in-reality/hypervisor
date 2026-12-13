//! `apply`, `plan`, `delete` and `list`: a guest's definition, written and read as the command
//! line states it.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use hypervisor_core::config::{self, Bytes, Config, Forward, Share, Sound, Usb};
use hypervisor_core::plan::{self, Effect, Plan};
use serde::Serialize;

use crate::control::{self, Display, Displayed};
use crate::launchd::{Agent, Job};
use crate::store::{self, Store};
use crate::{Error, file};

/// A guest's definition as `apply` and `plan` take it. Each run states the whole definition: a
/// flag left out is its default, not the value it had.
#[derive(clap::Args, Debug)]
pub struct Definition {
    /// The guest's name and host name: lowercase letters, digits and `-`.
    pub name: String,
    /// Memory, as `12GiB`; lowered live, raised at restart. Default: the Mac's less 2 GiB.
    #[arg(long, value_name = "SIZE")]
    memory: Option<Bytes>,
    /// The disk's size: `disk.raw` grows to at least this at a start.
    #[arg(long, value_name = "SIZE")]
    disk: Option<Bytes>,
    /// Do not mount the guest's home at ~/<name>; by default it is mounted while the guest runs
    /// and exports it.
    #[arg(long)]
    no_home: bool,
    /// Give the guest none of the Mac's sound; by default it has output and input.
    #[arg(long, conflicts_with = "sound")]
    no_sound: bool,
    /// Give the guest only these of the Mac's sound streams; repeat for both.
    #[arg(long, value_enum, value_name = "STREAM")]
    sound: Vec<Stream>,
    /// Give the guest /dev/kvm, where the Mac supports it.
    #[arg(long)]
    nested_virtualization: bool,
    /// Run x86-64 binaries through Rosetta, where it is installed.
    #[arg(long)]
    rosetta: bool,
    /// Share a Mac directory (virtiofs); `:ro` makes it read-only. Repeatable.
    #[arg(long, value_name = "PATH[:ro]", value_parser = share)]
    share: Vec<Share>,
    /// Carry a TCP listener on the Mac to a guest vsock port. Repeatable.
    #[arg(long, value_name = "ADDRESS:PORT=vsock:PORT", value_parser = forward)]
    forward: Vec<Forward>,
    /// Attach a disk image as USB mass storage; `:ro` makes it read-only. Repeatable.
    #[arg(long, value_name = "IMAGE[:ro]", value_parser = usb)]
    usb: Vec<Usb>,
    /// Record a label, as its owner's; `list` shows it. Repeatable.
    #[arg(long, value_name = "KEY=VALUE", value_parser = label)]
    label: Vec<(String, String)>,
    /// Print the changes as JSON.
    #[arg(long)]
    json: bool,
}

/// A sound stream of the Mac's.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Output,
    Input,
}

/// `<path>` or `<path>:ro`.
fn read_only(text: &str) -> (PathBuf, bool) {
    match text.strip_suffix(":ro") {
        Some(path) => (path.into(), true),
        None => (text.into(), false),
    }
}

fn share(text: &str) -> Result<Share, String> {
    let (path, read_only) = read_only(text);
    Ok(Share { path, read_only })
}

fn usb(text: &str) -> Result<Usb, String> {
    let (image, read_only) = read_only(text);
    Ok(Usb { image, read_only })
}

/// `<address>:<port>=vsock:<port>`, as `plan` shows a forward.
fn forward(text: &str) -> Result<Forward, String> {
    let (listen, guest) = text
        .split_once("=vsock:")
        .ok_or("write `<address>:<port>=vsock:<port>`")?;
    Ok(Forward {
        listen: listen
            .parse()
            .map_err(|error| format!("`{listen}`: {error}"))?,
        guest: guest
            .parse()
            .map_err(|error| format!("`{guest}`: {error}"))?,
    })
}

fn label(text: &str) -> Result<(String, String), String> {
    let (key, value) = text.split_once('=').ok_or("write `<key>=<value>`")?;
    Ok((key.to_owned(), value.to_owned()))
}

impl Definition {
    /// The guest's configuration in `store`.
    pub fn config(&self, store: &Store) -> Result<Config, Error> {
        config::name(&self.name)?;
        let config = Config {
            name: self.name.clone(),
            directory: store.directory(&self.name),
            disk_size: self.disk,
            memory: self.memory,
            sound: Sound {
                output: !self.no_sound
                    && (self.sound.is_empty() || self.sound.contains(&Stream::Output)),
                input: !self.no_sound
                    && (self.sound.is_empty() || self.sound.contains(&Stream::Input)),
            },
            home: !self.no_home,
            nested_virtualization: self.nested_virtualization,
            rosetta: self.rosetta,
            shares: self.share.clone(),
            forwards: self.forward.clone(),
            usb: self.usb.clone(),
            labels: self.label.iter().cloned().collect(),
        };
        config.check()?;
        Ok(config)
    }
}

/// The Mac's limits.
fn host() -> Result<config::Host, Error> {
    #[cfg(target_os = "macos")]
    return Ok(vz::host());
    #[cfg(not(target_os = "macos"))]
    Err(Error::Unsupported)
}

/// What the definition changes: against the running guest, or its start.
fn plan_of(store: &Store, config: &Config) -> Result<Plan, Error> {
    let running = store.running(&config.name);
    let peers = store.peers(&config.name);
    Ok(plan::plan(running.as_ref(), config, &host()?, &peers))
}

/// One change as `--json` prints it.
#[derive(Serialize)]
struct Changed<'a> {
    property: &'a str,
    old: &'a str,
    new: &'a str,
    /// `starts`, `live`, `at restart`, `reduced` or `refused`.
    effect: &'a str,
    /// Why a change is reduced or refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

/// Prints the plan's lines, or its changes as one JSON array.
fn print(plan: &Plan, json: bool) {
    if !json {
        return print!("{plan}");
    }
    let changes: Vec<Changed> = plan
        .changes
        .iter()
        .map(|change| {
            let (effect, reason) = match &change.effect {
                Effect::Starts => ("starts", None),
                Effect::Live => ("live", None),
                Effect::AtRestart => ("at restart", None),
                Effect::Reduced(reason) => ("reduced", Some(reason.as_str())),
                Effect::Refused(reason) => ("refused", Some(reason.as_str())),
            };
            Changed {
                property: &change.property,
                old: &change.old,
                new: &change.new,
                effect,
                reason,
            }
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string(&changes).expect("changes write as JSON")
    );
}

/// The exit status of a plan: failure when a change is refused.
fn status(plan: &Plan) -> ExitCode {
    if plan.refused() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// `hypervisor plan`: prints what `apply` would change, and changes nothing.
pub fn plan(store: &Store, definition: &Definition) -> Result<ExitCode, Error> {
    let plan = plan_of(store, &definition.config(store)?)?;
    print(&plan, definition.json);
    Ok(status(&plan))
}

/// `hypervisor apply`: defines the guest, or replaces its definition, which a running guest
/// applies within 2 s; a new guest's disk is written from `image` (`-`, standard input). Then
/// makes sure its launchd agent is loaded, which starts it. Prints the plan; nothing is written
/// when it refuses a change.
pub fn apply(
    store: &Store,
    definition: &Definition,
    image: Option<&Path>,
) -> Result<ExitCode, Error> {
    let config = definition.config(store)?;
    let disk = config.disk();
    if image.is_none() && !disk.exists() {
        return Err(Error::NoDisk(config.name));
    }
    let plan = plan_of(store, &config)?;
    if plan.refused() {
        print(&plan, definition.json);
        return Ok(ExitCode::FAILURE);
    }

    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config.directory)
        .map_err(file(&config.directory))?;
    if let Some(image) = image.filter(|_| !disk.exists()) {
        write_disk(image, &disk)?;
    }
    let path = config.definition();
    if store.read(&config.name).ok().as_ref() != Some(&config) {
        store::replace(&path, &config.to_toml())?;
    }

    let program = std::env::current_exe().map_err(Error::Program)?;
    let root = std::env::var_os(config::ROOT_VARIABLE).map(PathBuf::from);
    let job = Job {
        name: &config.name,
        program: &program,
        log: &config.log(),
        root: root.as_deref().filter(|root| !root.as_os_str().is_empty()),
    };
    let agent = Agent::new(&store.home, &config.name);
    let written = agent.write(&job.plist())?;
    if !agent.loaded() {
        agent.bootstrap()?;
    } else if written {
        eprintln!(
            "the launchd agent of `{}` changed: launchd loads it at the next login",
            config.name
        );
    }
    print(&plan, definition.json);
    Ok(ExitCode::SUCCESS)
}

/// How much of the image is read and written at a time; a block of zeros is skipped, so the disk
/// is sparse where the image is zero.
const BLOCK: usize = 1 << 20;

/// Writes the image at `image` (`-`: standard input) to `disk` through a file beside it, sparse
/// where the image is zero, mode 0600.
fn write_disk(image: &Path, disk: &Path) -> Result<(), Error> {
    let part = disk.with_extension("part");
    let written = if image == Path::new("-") {
        copy_sparse(io::stdin().lock(), &part)
    } else {
        File::open(image)
            .map_err(file(image))
            .and_then(|source| copy_sparse(source, &part))
    };
    let renamed = written.and_then(|()| fs::rename(&part, disk).map_err(file(disk)));
    if renamed.is_err() {
        // What is left of the copy is of no use.
        let _ = fs::remove_file(&part);
    }
    renamed
}

/// Copies `source` into a new file at `path`, skipping blocks of zeros, and syncs it.
fn copy_sparse(source: impl Read, path: &Path) -> Result<(), Error> {
    let mut source = BufReader::with_capacity(BLOCK, source);
    let mut target = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(file(path))?;
    target
        .set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(file(path))?;
    let mut block = vec![0; BLOCK];
    let mut length = 0u64;
    loop {
        let read = fill(&mut source, &mut block).map_err(Error::Image)?;
        if read == 0 {
            break;
        }
        let data = &block[..read];
        if data.iter().all(|&byte| byte == 0) {
            target
                .seek(SeekFrom::Current(read as i64))
                .map_err(file(path))?;
        } else {
            target.write_all(data).map_err(file(path))?;
        }
        length += read as u64;
    }
    target.set_len(length).map_err(file(path))?;
    target.sync_all().map_err(file(path))
}

/// Reads until `block` is full or the source ends; returns the bytes read.
fn fill(source: &mut impl Read, block: &mut [u8]) -> io::Result<usize> {
    let mut read = 0;
    while read < block.len() {
        match source.read(&mut block[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(read)
}

/// How long `delete` waits for the guest to stop: launchd's `ExitTimeOut`.
const STOPS: Duration = Duration::from_secs(60);

/// `hypervisor delete`: unloads the guest's agent, which stops it, and removes the agent and the
/// guest's directory, its disk with it.
pub fn delete(store: &Store, name: &str) -> Result<ExitCode, Error> {
    config::name(name)?;
    let agent = Agent::new(&store.home, name);
    let directory = store.directory(name);
    let loaded = agent.loaded();
    if !loaded && !agent.path.exists() && !directory.exists() {
        return Err(Error::Undefined(name.to_owned()));
    }
    if loaded {
        agent.bootout()?;
    }
    match fs::remove_file(&agent.path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(file(&agent.path)(error));
        }
        _ => {}
    }
    let began = Instant::now();
    while store.running(name).is_some() {
        if began.elapsed() > STOPS {
            return Err(Error::Unstopped(name.to_owned()));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    match fs::remove_dir_all(&directory) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(file(&directory)(error)),
        _ => Ok(ExitCode::SUCCESS),
    }
}

/// A guest as `list --json` prints it.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub name: String,
    pub running: bool,
    /// The memory and disk size the definition asks for.
    pub memory: Option<Bytes>,
    pub disk: Option<Bytes>,
    pub labels: BTreeMap<String, String>,
    /// The open displays' numbers.
    pub displays: Vec<usize>,
}

/// Every defined guest of `store`; a definition that does not read is skipped with a line on
/// standard error.
fn listed(store: &Store) -> Vec<Listed> {
    store
        .guests()
        .into_iter()
        .filter_map(|name| {
            let config = store
                .read(&name)
                .inspect_err(|error| eprintln!("{}", crate::chain(error)))
                .ok()?;
            let socket = config.control_socket();
            let running = control::state(&socket).is_some();
            let displays = match running.then(|| control::display(&socket, Display::List)) {
                Some(Some(Displayed::Open(open))) => open.iter().map(|open| open.display).collect(),
                _ => Vec::new(),
            };
            Some(Listed {
                name,
                running,
                memory: config.memory,
                disk: config.disk_size,
                labels: config.labels,
                displays,
            })
        })
        .collect()
}

/// `hypervisor list`: a line per guest, or one JSON array.
pub fn list(store: &Store, json: bool) -> Result<ExitCode, Error> {
    let guests = listed(store);
    if json {
        println!(
            "{}",
            serde_json::to_string(&guests).expect("a list writes as JSON")
        );
    } else {
        print!("{}", table(&guests));
    }
    Ok(ExitCode::SUCCESS)
}

/// The guests as columns: name, state, memory, disk, open displays, labels.
fn table(guests: &[Listed]) -> String {
    let none = || "-".to_owned();
    let rows: Vec<[String; 6]> = std::iter::once(
        ["NAME", "STATE", "MEMORY", "DISK", "DISPLAYS", "LABELS"].map(str::to_owned),
    )
    .chain(guests.iter().map(|guest| {
        let join = |values: Vec<String>| {
            if values.is_empty() {
                none()
            } else {
                values.join(",")
            }
        };
        [
            guest.name.clone(),
            if guest.running { "running" } else { "stopped" }.to_owned(),
            guest.memory.map_or_else(none, |memory| memory.to_string()),
            guest.disk.map_or_else(none, |disk| disk.to_string()),
            join(guest.displays.iter().map(ToString::to_string).collect()),
            join(
                guest
                    .labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect(),
            ),
        ]
    }))
    .collect();
    let widths: Vec<usize> = (0..6)
        .map(|column| rows.iter().map(|row| row[column].len()).max().unwrap_or(0))
        .collect();
    rows.iter()
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(&widths)
                .map(|(cell, width)| format!("{cell:width$}"))
                .collect();
            format!("{}\n", line.join("  ").trim_end())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use hypervisor_core::config::GIB;

    #[derive(Parser)]
    struct Command {
        #[command(flatten)]
        definition: Definition,
    }

    fn definition(arguments: &[&str]) -> Result<Definition, clap::Error> {
        let arguments = std::iter::once("apply").chain(arguments.iter().copied());
        Command::try_parse_from(arguments).map(|command| command.definition)
    }

    fn store() -> Store {
        Store {
            root: "/Users/dyl/.hypervisor".into(),
            home: "/Users/dyl".into(),
        }
    }

    #[test]
    fn the_command_line_is_the_whole_definition() {
        let definition = definition(&[
            "vm",
            "--memory",
            "12GiB",
            "--disk",
            "200GiB",
            "--share",
            "/Users/dyl/code:ro",
            "--forward",
            "127.0.0.1:8080=vsock:80",
            "--usb",
            "/Users/dyl/extra.img",
            "--label",
            "owner=locket",
            "--label",
            "locket/id=a=b",
        ])
        .unwrap();
        let config = definition.config(&store()).unwrap();
        let text = "memory = \"12GiB\"\ndisk_size = \"200GiB\"\nhome = true\n\
                    sound = { output = true, input = true }\n\
                    [[share]]\npath = \"/Users/dyl/code\"\nread_only = true\n\
                    [[forward]]\nguest = 80\nlisten = \"127.0.0.1:8080\"\n\
                    [[usb]]\nimage = \"/Users/dyl/extra.img\"\n\
                    [labels]\nowner = \"locket\"\n\"locket/id\" = \"a=b\"";
        let directory = Path::new("/Users/dyl/.hypervisor/vm");
        assert_eq!(config, Config::parse("vm", directory, text).unwrap());
        assert_eq!(
            Config::parse("vm", directory, &config.to_toml()).unwrap(),
            config
        );
        // Nothing stated is everything at its default: the home and both sound streams on.
        let bare = self::definition(&["vm"]).unwrap().config(&store()).unwrap();
        let on = "home = true\nsound = { output = true, input = true }";
        assert_eq!(bare, Config::parse("vm", directory, on).unwrap());
        assert_eq!(bare.memory, None);
        let config = |arguments: &[&str]| {
            let config = self::definition(arguments)
                .unwrap()
                .config(&store())
                .unwrap();
            (config.home, config.sound.output, config.sound.input)
        };
        assert_eq!(
            config(&["vm", "--no-home", "--no-sound"]),
            (false, false, false)
        );
        assert_eq!(config(&["vm", "--sound", "output"]), (true, true, false));
        assert_eq!(config(&["vm", "--sound=input"]), (true, false, true));
    }

    #[test]
    fn a_wrong_value_is_refused() {
        for arguments in [
            &["vm", "--memory", "12GB"][..],
            &["vm", "--forward", "127.0.0.1:8080=80"],
            &["vm", "--forward", "8080=vsock:80"],
            &["vm", "--label", "owner"],
            &["vm", "--sound", "both"],
            &["vm", "--no-sound", "--sound", "input"],
            &["vm", "--home"],
        ] {
            assert!(definition(arguments).is_err(), "{arguments:?}");
        }
        for arguments in [
            &["Vm"][..],
            &["vm", "--share", "code"],
            &["vm", "--label", "a b=c"],
        ] {
            let definition = definition(arguments).unwrap();
            assert!(definition.config(&store()).is_err(), "{arguments:?}");
        }
    }

    #[test]
    fn an_image_is_written_sparse() {
        let dir = tempfile::tempdir().unwrap();
        let mut image = vec![0u8; 3 * BLOCK + 10];
        image[BLOCK + 5] = 1;
        image[3 * BLOCK + 9] = 2;
        let source = dir.path().join("image.raw");
        fs::write(&source, &image).unwrap();
        let disk = dir.path().join("disk.raw");
        write_disk(&source, &disk).unwrap();
        assert_eq!(fs::read(&disk).unwrap(), image);
        assert_eq!(
            fs::metadata(&disk).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!dir.path().join("disk.part").exists());
        // A missing image leaves nothing behind.
        let missing = write_disk(&dir.path().join("none"), &dir.path().join("other.raw"));
        assert!(matches!(missing, Err(Error::File { .. })));
        assert!(!dir.path().join("other.part").exists());
        // A trailing block of zeros keeps the length.
        let zeros = dir.path().join("zeros.raw");
        fs::write(&zeros, vec![0u8; BLOCK + 1]).unwrap();
        write_disk(&zeros, &disk.with_file_name("z.raw")).unwrap();
        assert_eq!(
            fs::metadata(dir.path().join("z.raw")).unwrap().len(),
            BLOCK as u64 + 1
        );
    }

    #[test]
    fn the_table_aligns_its_columns() {
        let guests = [
            Listed {
                name: "vm".into(),
                running: true,
                memory: Some(Bytes(12 * GIB)),
                disk: Some(Bytes(200 * GIB)),
                labels: BTreeMap::from([("owner".into(), "locket".into())]),
                displays: vec![0, 1],
            },
            Listed {
                name: "scratch".into(),
                running: false,
                memory: None,
                disk: None,
                labels: BTreeMap::new(),
                displays: vec![],
            },
        ];
        assert_eq!(
            table(&guests),
            "NAME     STATE    MEMORY  DISK    DISPLAYS  LABELS\n\
             vm       running  12GiB   200GiB  0,1       owner=locket\n\
             scratch  stopped  -       -       -         -\n"
        );
        assert_eq!(
            serde_json::to_string(&guests[0]).unwrap(),
            r#"{"name":"vm","running":true,"memory":"12GiB","disk":"200GiB","labels":{"owner":"locket"},"displays":[0,1]}"#
        );
    }
}
