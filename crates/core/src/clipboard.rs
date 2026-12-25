//! The clipboard between the Mac and a guest's Wayland session, over one vsock connection, which also
//! carries the session's outputs to the Mac.
//!
//! The hypervisor connects to the guest's vsock port [`PORT`], where the session's agent listens. Both sides
//! send the same messages, one JSON object per line; `Data` is followed by its bytes. A side tells the other
//! what its clipboard holds whenever that changes, and the other asks for what it needs. Requests are
//! answered in order. A file is asked for by its number in the list of names that its side sent last, so
//! neither side learns a path of the other's or names one to it.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::input::Output;
use crate::log;

/// The session agent's vsock port in the guest.
pub const PORT: u32 = 1026;

/// The directory below the user's home for copies of the other side's files.
pub const COPIES: &str = "Downloads/clipboard";

/// The longest line of a message, in bytes.
const LINE: u64 = 64 << 10;

/// The most bytes of a text, an image or a list of names.
const HELD: u64 = 256 << 20;

/// The requests that wait to be answered at most, before no more are read.
const REQUESTS: usize = 16;

/// A kind of content that a clipboard holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Text,
    /// A PNG image.
    Png,
    Files,
}

/// What a clipboard holds, or some of it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Contents {
    /// Plain text.
    pub text: Option<String>,
    /// A PNG image.
    pub png: Option<Vec<u8>>,
    /// Files of the side that has them.
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Message {
    /// The sender's clipboard changed; it holds these kinds.
    Offer(Vec<Kind>),
    /// Asks for the receiver's clipboard: its text, its image, or its files' names as a JSON list.
    Want(Kind),
    /// Asks for the file of this number in the list of names that the receiver sent last.
    File(usize),
    /// Answers a request: `length` bytes follow.
    Data { length: u64 },
    /// Answers a request that the sender cannot meet.
    Unavailable,
    /// The guest's displays' outputs in its compositor's layout, every one that has its place.
    Outputs(Vec<Output>),
}

/// One side's clipboard, as the other side reaches it.
pub trait Clipboard: Send + Sync + 'static {
    /// The clipboard of the other side, `peer`, changed and holds `kinds`. Not called for a change that
    /// another has followed.
    fn offered(&self, peer: &Peer, kinds: Vec<Kind>);
    /// This side's clipboard, of `kind` alone.
    fn read(&self, kind: Kind) -> Contents;
    /// The other side's outputs, as the guest's side sends them.
    fn outputs(&self, _outputs: Vec<Output>) {}
}

/// A chunk of an answer; an empty chunk ends it.
type Chunk = io::Result<Vec<u8>>;

/// A request that waits for its answer.
struct Waiting {
    /// The longest answer that it takes, in bytes.
    most: u64,
    chunks: SyncSender<Chunk>,
}

/// The other side of a connection.
pub struct Peer {
    writer: Mutex<Box<dyn Write + Send>>,
    /// The requests that wait for answers, in the order sent; `None` once the connection has ended.
    waiting: Mutex<Option<VecDeque<Waiting>>>,
    /// Signalled when the connection has ended.
    ended: Condvar,
    /// Where the other side's files are copied.
    copies: PathBuf,
}

/// Starts the connection's threads, which end with it: one reads; one answers the other side's requests
/// from `clipboard`; and one tells `clipboard` of the other side's changes. The other side's files are copied
/// into `copies`.
pub fn connect(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    clipboard: Arc<dyn Clipboard>,
    copies: PathBuf,
) -> Arc<Peer> {
    let peer = Arc::new(Peer {
        writer: Mutex::new(Box::new(writer)),
        waiting: Mutex::new(Some(VecDeque::new())),
        ended: Condvar::new(),
        copies,
    });
    let (requests, queue) = mpsc::sync_channel(REQUESTS);
    let (changed, changes) = mpsc::sync_channel(1);
    let offer = Arc::new(Mutex::new(None));
    thread::spawn({
        let (peer, clipboard) = (Arc::clone(&peer), Arc::clone(&clipboard));
        move || {
            let mut files = Vec::new();
            for request in queue {
                if peer.answer(&*clipboard, &mut files, request).is_err() {
                    break;
                }
            }
        }
    });
    thread::spawn({
        let (peer, clipboard, offer) = (
            Arc::clone(&peer),
            Arc::clone(&clipboard),
            Arc::clone(&offer),
        );
        move || {
            for () in changes {
                let newest = offer.lock().unwrap().take();
                if let Some(kinds) = newest {
                    clipboard.offered(&peer, kinds);
                }
            }
        }
    });
    thread::spawn({
        let peer = Arc::clone(&peer);
        move || {
            let offered = |kinds| {
                *offer.lock().unwrap() = Some(kinds);
                // One that is full is about to be read.
                let _ = changed.try_send(());
            };
            // However the connection ended, it has ended: requests still waiting see their answer end.
            let _ = peer.read_messages(BufReader::new(reader), &*clipboard, &requests, offered);
            peer.waiting.lock().unwrap().take();
            peer.ended.notify_all();
        }
    });
    peer
}

impl Peer {
    /// Whether the connection has ended.
    pub fn closed(&self) -> bool {
        self.waiting.lock().unwrap().is_none()
    }

    /// Waits until the connection has ended.
    pub fn wait(&self) {
        let waiting = self.waiting.lock().unwrap();
        drop(self.ended.wait_while(waiting, |waiting| waiting.is_some()));
    }

    /// Tells the other side what this side's clipboard holds now.
    pub fn offer(&self, kinds: Vec<Kind>) -> io::Result<()> {
        self.send(&Message::Offer(kinds))
    }

    /// Tells the other side where the guest's compositor lays out its displays.
    pub fn outputs(&self, outputs: Vec<Output>) -> io::Result<()> {
        self.send(&Message::Outputs(outputs))
    }

    /// The other side's clipboard, of `kinds`. Its files are copies, each under its name in a new directory,
    /// so that none replaces another; one that cannot be copied, or is larger than the `room` that this side has
    /// for it in bytes, is left out.
    pub fn read(&self, kinds: &[Kind], room: impl Fn() -> u64) -> io::Result<Contents> {
        let mut contents = Contents::default();
        for kind in kinds {
            let mut data = Vec::new();
            self.request(&Message::Want(*kind), HELD, &mut data)?;
            match kind {
                Kind::Text => contents.text = String::from_utf8(data).ok(),
                Kind::Png => contents.png = Some(data),
                Kind::Files => {
                    let names: Vec<String> = serde_json::from_slice(&data)?;
                    let mut failed = None;
                    for (number, name) in names.iter().enumerate() {
                        match self.copy(number, name, &room) {
                            Ok(copy) => contents.files.push(copy),
                            Err(error) => failed = Some(error),
                        }
                    }
                    if let Some(error) = failed {
                        let left = names.len() - contents.files.len();
                        log!(
                            "{left} of the clipboard's {} files not copied: {error}",
                            names.len()
                        );
                    }
                }
            }
        }
        Ok(contents)
    }

    /// Copies the other side's file `number`, which it calls `name`; where the copy is.
    fn copy(&self, number: usize, name: &str, room: impl Fn() -> u64) -> io::Result<PathBuf> {
        if Path::new(name).file_name() != Some(name.as_ref()) {
            return Err(io::ErrorKind::InvalidFilename.into());
        }
        std::fs::create_dir_all(&self.copies)?;
        // Removed again unless the copy is whole.
        let directory = tempfile::Builder::new()
            .prefix("")
            .tempdir_in(&self.copies)?;
        let mut file = File::create_new(directory.path().join(name))?;
        self.request(&Message::File(number), room(), &mut file)?;
        Ok(directory.keep().join(name))
    }

    fn send(&self, message: &Message) -> io::Result<()> {
        send(&mut *self.writer.lock().unwrap(), message)
    }

    /// Sends the request `message` and writes its answer to `to`, unless that is longer than `most` bytes.
    fn request(&self, message: &Message, most: u64, to: &mut impl Write) -> io::Result<()> {
        let (sender, chunks) = mpsc::sync_channel(4);
        {
            // Held for both, so that the requests wait in the order sent.
            let mut writer = self.writer.lock().unwrap();
            match &mut *self.waiting.lock().unwrap() {
                Some(waiting) => waiting.push_back(Waiting {
                    most,
                    chunks: sender,
                }),
                None => return Err(io::ErrorKind::BrokenPipe.into()),
            }
            send(&mut *writer, message)?;
        }
        receive(&chunks, to)
    }

    /// Reads messages until the connection ends.
    fn read_messages(
        &self,
        mut reader: impl BufRead,
        clipboard: &dyn Clipboard,
        requests: &SyncSender<Message>,
        offered: impl Fn(Vec<Kind>),
    ) -> io::Result<()> {
        let next = || self.waiting.lock().unwrap().as_mut()?.pop_front();
        let mut line = String::new();
        loop {
            line.clear();
            if (&mut reader).take(LINE).read_line(&mut line)? == 0 {
                return Ok(());
            }
            match serde_json::from_str(&line)? {
                Message::Offer(kinds) => offered(kinds),
                Message::Outputs(outputs) => clipboard.outputs(outputs),
                request @ (Message::Want(_) | Message::File(_)) => {
                    // The answering thread ends only when a write failed; reading ends next.
                    let _ = requests.send(request);
                }
                Message::Data { length } => forward(&mut reader, length, next())?,
                Message::Unavailable => {
                    if let Some(waiting) = next() {
                        let _ = waiting.chunks.send(Err(io::ErrorKind::NotFound.into()));
                    }
                }
            }
        }
    }

    /// Answers the other side's `request` from `clipboard`. `files` are those whose names were sent last.
    fn answer(
        &self,
        clipboard: &dyn Clipboard,
        files: &mut Vec<PathBuf>,
        request: Message,
    ) -> io::Result<()> {
        let held = match request {
            Message::File(number) => return self.send_file(files.get(number)),
            Message::Want(Kind::Text) => clipboard.read(Kind::Text).text.map(String::into_bytes),
            Message::Want(Kind::Png) => clipboard.read(Kind::Png).png,
            Message::Want(Kind::Files) => {
                *files = clipboard.read(Kind::Files).files;
                let name = |path: &PathBuf| Some(path.file_name()?.to_string_lossy().into_owned());
                let names: Vec<String> = files
                    .iter()
                    .map(|path| name(path).unwrap_or_default())
                    .collect();
                Some(serde_json::to_vec(&names)?)
            }
            _ => return Ok(()),
        };
        match held {
            Some(bytes) => self.send_data(bytes.len() as u64, &bytes[..]),
            None => self.send(&Message::Unavailable),
        }
    }

    /// Sends the file at `path`, or `Unavailable` if there is none that can be read, as for a folder.
    fn send_file(&self, path: Option<&PathBuf>) -> io::Result<()> {
        let open = |path: &PathBuf| {
            let file = path.is_file().then(|| File::open(path).ok())??;
            Some((file.metadata().ok()?.len(), file))
        };
        match path.and_then(open) {
            Some((length, file)) => self.send_data(length, file),
            None => self.send(&Message::Unavailable),
        }
    }

    /// Sends `length` bytes of `source`, with zeroes for those that it lacks, as a file that shrank does.
    fn send_data(&self, length: u64, source: impl Read) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        send(&mut *writer, &Message::Data { length })?;
        io::copy(&mut source.chain(io::repeat(0)).take(length), &mut *writer)?;
        writer.flush()
    }
}

fn send(writer: &mut dyn Write, message: &Message) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

/// Passes `length` bytes of `reader` to the waiting request in chunks, then the empty chunk.
/// Without a waiting request, or one that takes so many, or once the request has stopped listening, the bytes
/// are read and dropped, which keeps the stream at the next message.
fn forward(reader: &mut impl Read, length: u64, waiting: Option<Waiting>) -> io::Result<()> {
    let waiting = waiting.and_then(|Waiting { most, chunks }| {
        if length <= most {
            return Some(chunks);
        }
        let _ = chunks.send(Err(io::ErrorKind::FileTooLarge.into()));
        None
    });
    let mut left = length;
    while left > 0 {
        let mut chunk = vec![0; left.min(256 << 10) as usize];
        reader.read_exact(&mut chunk)?;
        left -= chunk.len() as u64;
        if let Some(waiting) = &waiting {
            let _ = waiting.send(Ok(chunk));
        }
    }
    if let Some(waiting) = waiting {
        let _ = waiting.send(Ok(Vec::new()));
    }
    Ok(())
}

/// Writes an answer's chunks to `to` until the empty chunk.
fn receive(chunks: &Receiver<Chunk>, to: &mut impl Write) -> io::Result<()> {
    loop {
        match chunks.recv() {
            Ok(Ok(chunk)) if chunk.is_empty() => return Ok(()),
            Ok(Ok(chunk)) => to.write_all(&chunk)?,
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use proptest::prelude::*;

    use super::*;

    const ALL: [Kind; 3] = [Kind::Text, Kind::Png, Kind::Files];

    /// A clipboard that holds `contents`, and takes note of what the other side tells it.
    #[derive(Default)]
    struct Fixed {
        contents: Contents,
        offers: Mutex<Vec<Vec<Kind>>>,
        outputs: Mutex<Vec<Output>>,
    }

    impl Clipboard for Fixed {
        fn offered(&self, _: &Peer, kinds: Vec<Kind>) {
            self.offers.lock().unwrap().push(kinds);
        }
        fn read(&self, kind: Kind) -> Contents {
            let contents = self.contents.clone();
            match kind {
                Kind::Text => Contents {
                    text: contents.text,
                    ..Contents::default()
                },
                Kind::Png => Contents {
                    png: contents.png,
                    ..Contents::default()
                },
                Kind::Files => Contents {
                    files: contents.files,
                    ..Contents::default()
                },
            }
        }
        fn outputs(&self, outputs: Vec<Output>) {
            *self.outputs.lock().unwrap() = outputs;
        }
    }

    /// The two ends of a connection between `clipboards`, whose copies go to `directory`.
    fn pair(clipboards: [Arc<Fixed>; 2], directory: &Path) -> [Arc<Peer>; 2] {
        let (a, b) = UnixStream::pair().unwrap();
        let [first, second] = clipboards;
        [(a, first, "a"), (b, second, "b")].map(|(stream, clipboard, copies)| {
            let writer = stream.try_clone().unwrap();
            connect(stream, writer, clipboard, directory.join(copies))
        })
    }

    /// One end of a connection to a side with `clipboard`, to speak its messages by hand.
    fn raw(clipboard: Arc<Fixed>, copies: &Path) -> (BufReader<UnixStream>, Arc<Peer>) {
        let (raw, stream) = UnixStream::pair().unwrap();
        let writer = stream.try_clone().unwrap();
        (
            BufReader::new(raw),
            connect(stream, writer, clipboard, copies.into()),
        )
    }

    fn line(raw: &mut BufReader<UnixStream>) -> String {
        let mut line = String::new();
        raw.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// Whatever a text, an image and files hold and are named, the same arrives, on both sides at once.
        #[test]
        fn what_a_side_holds_arrives_on_the_other(
            text in "\\PC{0,64}",
            png in proptest::collection::vec(any::<u8>(), 0..2048),
            repeat in 1usize..400,
            names in proptest::collection::vec("[^/\0]{1,8}", 0..4),
        ) {
            prop_assume!(names.iter().all(|name| name != "." && name != ".."));
            let directory = tempfile::tempdir().unwrap();
            let named = names.iter().enumerate();
            let files: Vec<PathBuf> = named
                .map(|(number, name)| {
                    let parent = directory.path().join(number.to_string());
                    std::fs::create_dir(&parent).unwrap();
                    std::fs::write(parent.join(name), [&png[..], &[number as u8]].concat()).unwrap();
                    parent.join(name)
                })
                .collect();
            let contents = Contents { text: Some(text), png: Some(png.repeat(repeat)), files };
            let clipboard = Arc::new(Fixed { contents: contents.clone(), ..Fixed::default() });
            let ends = pair([Arc::clone(&clipboard), clipboard], directory.path());
            let read = ends.map(|end| thread::spawn(move || end.read(&ALL, || u64::MAX).unwrap()));
            for read in read {
                let read = read.join().unwrap();
                prop_assert_eq!(&read.text, &contents.text);
                prop_assert!(read.png == contents.png);
                prop_assert_eq!(read.files.len(), contents.files.len());
                for (copy, file) in read.files.iter().zip(&contents.files) {
                    prop_assert_eq!(copy.file_name(), file.file_name());
                    prop_assert!(std::fs::read(copy).unwrap() == std::fs::read(file).unwrap());
                }
            }
        }
    }

    #[test]
    fn a_side_gives_only_the_files_that_its_clipboard_holds() {
        let directory = tempfile::tempdir().unwrap();
        let held = directory.path().join("held");
        std::fs::write(&held, "held").unwrap();
        let files = vec![held, directory.path().into(), directory.path().join("gone")];
        let contents = Contents {
            files,
            ..Contents::default()
        };
        let clipboard = Arc::new(Fixed {
            contents,
            ..Fixed::default()
        });
        let (mut raw, _peer) = raw(clipboard, directory.path());
        // The bytes that answer a request, if any do.
        let mut ask = |request: &str| {
            writeln!(raw.get_mut(), "{request}").unwrap();
            let Message::Data { length } = serde_json::from_str(&line(&mut raw)).unwrap() else {
                return None;
            };
            let mut data = vec![0; length as usize];
            raw.read_exact(&mut data).unwrap();
            Some(String::from_utf8(data).unwrap())
        };
        assert_eq!(ask(r#"{"file":0}"#), None, "no names were asked for");
        assert_eq!(ask(r#"{"want":"text"}"#), None);
        assert!(
            ask(r#"{"want":"files"}"#)
                .unwrap()
                .starts_with(r#"["held","#)
        );
        let files = [0, 1, 2, 3].map(|number| ask(&format!(r#"{{"file":{number}}}"#)));
        assert_eq!(files, [Some("held".into()), None, None, None]);
    }

    #[test]
    fn a_name_that_is_a_path_is_not_copied() {
        let directory = tempfile::tempdir().unwrap();
        let copies = directory.path().join("copies");
        let (mut raw, peer) = raw(Arc::default(), &copies);
        let read = thread::spawn(move || peer.read(&[Kind::Files], || u64::MAX).unwrap());
        assert_eq!(line(&mut raw), r#"{"want":"files"}"#);
        let names = r#"["../up","/etc/passwd","..",".","","a/b","well"]"#;
        write!(
            raw.get_mut(),
            "{{\"data\":{{\"length\":{}}}}}\n{names}",
            names.len()
        )
        .unwrap();
        // The one whose name is one is asked for.
        assert_eq!(line(&mut raw), r#"{"file":6}"#);
        raw.get_mut()
            .write_all(b"{\"data\":{\"length\":2}}\nok")
            .unwrap();
        let files = read.join().unwrap().files;
        assert_eq!(files.len(), 1);
        assert!(files[0].starts_with(copies) && files[0].ends_with("well"));
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"ok");
    }

    /// The other side sends a file larger than the room and one that fits, and announces an endless text.
    #[test]
    fn an_answer_that_is_too_long_is_refused_before_it_comes() {
        let directory = tempfile::tempdir().unwrap();
        let copies = directory.path().join("copies");
        let (mut raw, peer) = raw(Arc::default(), &copies);
        let read = thread::spawn(move || {
            let files = peer.read(&[Kind::Files], || 4).unwrap().files;
            (files, peer.read(&[Kind::Text], || 4))
        });
        line(&mut raw);
        let mut answer = |bytes: &[u8]| {
            writeln!(raw.get_mut(), "{{\"data\":{{\"length\":{}}}}}", bytes.len()).unwrap();
            raw.get_mut().write_all(bytes).unwrap();
            line(&mut raw)
        };
        answer(br#"["large","fits"]"#);
        assert_eq!(answer(b"12345"), r#"{"file":1}"#);
        assert_eq!(answer(b"1234"), r#"{"want":"text"}"#);
        writeln!(raw.get_mut(), "{{\"data\":{{\"length\":{}}}}}", u64::MAX).unwrap();
        drop(raw);
        let (files, text) = read.join().unwrap();
        assert_eq!(text.unwrap_err().kind(), io::ErrorKind::FileTooLarge);
        assert!(files.len() == 1 && files[0].ends_with("fits"));
        assert_eq!(std::fs::read_dir(copies).unwrap().count(), 1);
    }

    #[test]
    fn what_a_side_tells_reaches_the_other_past_data_nobody_asked_for() {
        let directory = tempfile::tempdir().unwrap();
        let clipboard = Arc::new(Fixed::default());
        let (mut raw, peer) = raw(Arc::clone(&clipboard), directory.path());
        raw.get_mut()
            .write_all(
                b"{\"data\":{\"length\":5}}\nstray\"unavailable\"\n{\"offer\":[\"png\"]}\n\
                  {\"outputs\":[{\"display\":1,\"x\":-960,\"y\":0,\"width\":960,\"height\":600}]}\n",
            )
            .unwrap();
        drop(raw);
        peer.wait();
        assert!(peer.closed() && peer.read(&[Kind::Text], || 0).is_err());
        let output = Output {
            display: 1,
            x: -960,
            y: 0,
            width: 960,
            height: 600,
        };
        assert_eq!(*clipboard.outputs.lock().unwrap(), [output]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while clipboard.offers.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(*clipboard.offers.lock().unwrap(), [[Kind::Png]]);
    }
}
