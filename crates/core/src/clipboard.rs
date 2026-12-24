//! The clipboard between the Mac and a guest's Wayland session, over one vsock connection, which
//! also carries the session's outputs to the Mac.
//!
//! The hypervisor connects to the guest's vsock port `PORT`, where the session's agent listens.
//! Both sides send the same messages, one JSON object per line; `Data` is followed by its bytes.
//! A side tells the other when its clipboard changes (`Offer`), and the other asks for the data it
//! needs (`Want`, `File`). Each side answers the other's requests in order. The guest's side
//! tells the Mac's where its compositor lays out the displays (`Outputs`), whenever that changes.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::input::Output;

/// The session agent's vsock port in the guest.
pub const PORT: u32 = 1026;

/// Text, UTF-8.
pub const TEXT: &str = "text/plain;charset=utf-8";
/// A PNG image.
pub const PNG: &str = "image/png";
/// Files, as `file://` URIs, one per line.
pub const URI_LIST: &str = "text/uri-list";

/// The directory below the user's home where a side copies the other side's files.
pub const COPIES: &str = "Downloads/clipboard";

/// The MIME types a Wayland client may offer text under, in order of preference.
const TEXT_TYPES: [&str; 4] = [TEXT, "text/plain", "UTF8_STRING", "STRING"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    /// The sender's clipboard changed; it holds these MIME types.
    Offer { types: Vec<String> },
    /// Asks for the receiver's clipboard in a MIME type.
    Want { mime: String },
    /// Asks for a file the receiver's clipboard names.
    File { path: PathBuf },
    /// Answers a request: `length` bytes follow.
    Data { length: u64 },
    /// Answers a request the receiver cannot meet.
    Unavailable,
    /// The guest's displays' outputs in its compositor's layout, every one that has its place.
    Outputs { outputs: Vec<Output> },
}

/// One side's clipboard, as the other side reaches it.
pub trait Clipboard: Send + Sync + 'static {
    /// The other side's clipboard changed and holds `types`. Called on the connection's reader
    /// thread, so it must not wait for answers from the other side.
    fn offered(&self, types: Vec<String>);
    /// This side's clipboard in `mime`.
    fn data(&self, mime: &str) -> Option<Vec<u8>>;
    /// A file this side's clipboard names, opened for reading.
    fn file(&self, path: &Path) -> Option<File>;
    /// The other side's outputs, as the guest's side sends them; called on the reader thread.
    fn outputs(&self, _outputs: Vec<Output>) {}
}

/// A chunk of an answer; an empty chunk ends it.
type Chunk = io::Result<Vec<u8>>;

/// The connection's writing half, and the requests waiting for answers in the order sent.
struct Writer {
    stream: Box<dyn Write + Send>,
    waiting: VecDeque<SyncSender<Chunk>>,
}

/// The other side of a connection.
pub struct Peer {
    writer: Mutex<Writer>,
    /// Whether the connection has ended.
    closed: (Mutex<bool>, Condvar),
}

/// Starts the connection's threads: one reads, passing the other side's offers to `clipboard`;
/// one answers the other side's requests from `clipboard`, in order. Both end with the connection.
pub fn connect(
    reader: impl Read + Send + 'static,
    writer: impl Write + Send + 'static,
    clipboard: Arc<dyn Clipboard>,
) -> Arc<Peer> {
    let peer = Arc::new(Peer {
        writer: Mutex::new(Writer {
            stream: Box::new(writer),
            waiting: VecDeque::new(),
        }),
        closed: (Mutex::new(false), Condvar::new()),
    });
    let (requests, queue) = mpsc::channel();
    let answering = Arc::clone(&peer);
    let answers = Arc::clone(&clipboard);
    thread::spawn(move || {
        for request in queue {
            if answering.answer(&*answers, request).is_err() {
                break;
            }
        }
    });
    let reading = Arc::clone(&peer);
    thread::spawn(move || {
        // However the connection ended, it has ended.
        let _ = reading.read(BufReader::new(reader), &*clipboard, &requests);
        // Requests still waiting see their answer end early.
        let mut writer = reading.writer.lock().unwrap();
        writer.waiting.clear();
        *reading.closed.0.lock().unwrap() = true;
        reading.closed.1.notify_all();
    });
    peer
}

impl Peer {
    /// Whether the connection has ended.
    pub fn closed(&self) -> bool {
        *self.closed.0.lock().unwrap()
    }

    /// Waits until the connection has ended.
    pub fn wait(&self) {
        let closed = self.closed.0.lock().unwrap();
        drop(self.closed.1.wait_while(closed, |closed| !*closed).unwrap());
    }

    /// Tells the other side this side's clipboard changed.
    pub fn offer(&self, types: Vec<String>) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        send(&mut writer.stream, &Message::Offer { types })
    }

    /// Tells the other side where the guest's compositor lays out its displays.
    pub fn outputs(&self, outputs: Vec<Output>) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        send(&mut writer.stream, &Message::Outputs { outputs })
    }

    /// The other side's clipboard in `mime`.
    pub fn want(&self, mime: &str) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.request(
            &Message::Want {
                mime: mime.to_owned(),
            },
            &mut data,
        )?;
        Ok(data)
    }

    /// Copies a file the other side's clipboard names to `to`.
    pub fn file(&self, path: &Path, to: &mut impl Write) -> io::Result<()> {
        self.request(
            &Message::File {
                path: path.to_owned(),
            },
            to,
        )
    }

    fn request(&self, message: &Message, to: &mut impl Write) -> io::Result<()> {
        let (sender, chunks) = mpsc::sync_channel(4);
        {
            let mut writer = self.writer.lock().unwrap();
            if self.closed() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            send(&mut writer.stream, message)?;
            writer.waiting.push_back(sender);
        }
        receive(&chunks, to)
    }

    /// Reads messages until the connection ends; requests go to the answering thread.
    fn read(
        &self,
        mut reader: impl BufRead,
        clipboard: &dyn Clipboard,
        requests: &Sender<Message>,
    ) -> io::Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Ok(());
            }
            match serde_json::from_str(&line)? {
                Message::Offer { types } => clipboard.offered(types),
                Message::Outputs { outputs } => clipboard.outputs(outputs),
                request @ (Message::Want { .. } | Message::File { .. }) => {
                    // The answering thread ends only when a write failed; reading ends next.
                    let _ = requests.send(request);
                }
                Message::Data { length } => {
                    let waiting = self.writer.lock().unwrap().waiting.pop_front();
                    forward(&mut (&mut reader).take(length), length, waiting)?;
                }
                Message::Unavailable => {
                    if let Some(waiting) = self.writer.lock().unwrap().waiting.pop_front() {
                        let _ = waiting.send(Err(io::ErrorKind::NotFound.into()));
                    }
                }
            }
        }
    }

    /// Answers a `Want` or a `File` from `clipboard`.
    fn answer(&self, clipboard: &dyn Clipboard, request: Message) -> io::Result<()> {
        match request {
            Message::Want { mime } => self.send_data(clipboard.data(&mime).map(io::Cursor::new)),
            Message::File { path } => self.send_data(clipboard.file(&path)),
            _ => Ok(()),
        }
    }

    /// Sends `Data` and the bytes of `source`, or `Unavailable`.
    fn send_data(&self, source: Option<impl Read + Length>) -> io::Result<()> {
        let mut writer = self.writer.lock().unwrap();
        let writer = &mut writer.stream;
        match source {
            Some(mut source) => {
                let length = source.length()?;
                send(writer, &Message::Data { length })?;
                let copied = io::copy(&mut (&mut source).take(length), writer)?;
                // A file that shrank meanwhile is padded to the length announced.
                io::copy(&mut io::repeat(0).take(length - copied), writer)?;
                writer.flush()
            }
            None => send(writer, &Message::Unavailable),
        }
    }
}

/// The length of what a source holds.
trait Length {
    fn length(&self) -> io::Result<u64>;
}

impl Length for io::Cursor<Vec<u8>> {
    fn length(&self) -> io::Result<u64> {
        Ok(self.get_ref().len() as u64)
    }
}

impl Length for File {
    fn length(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }
}

fn send(writer: &mut dyn Write, message: &Message) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

/// Passes `length` bytes of `reader` to the waiting request in chunks, then the empty chunk.
/// Without a waiting request, or once the request has stopped listening, the bytes are read and
/// dropped, which keeps the stream at the next message.
fn forward(
    reader: &mut impl Read,
    length: u64,
    waiting: Option<SyncSender<Chunk>>,
) -> io::Result<()> {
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

/// The type text is offered under in `types`, by preference.
pub fn text_type(types: &[String]) -> Option<&str> {
    TEXT_TYPES
        .into_iter()
        .find(|text| types.iter().any(|offered| offered == text))
}

/// The local files a `text/uri-list` names; other URIs and comments are skipped.
pub fn paths(uri_list: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(uri_list)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| url::Url::parse(line.trim()).ok()?.to_file_path().ok())
        .collect()
}

/// A `text/uri-list` of `paths`, each line ended by CRLF.
pub fn uri_list(paths: &[PathBuf]) -> Vec<u8> {
    paths
        .iter()
        .filter_map(|path| url::Url::from_file_path(path).ok())
        .map(|url| format!("{url}\r\n"))
        .collect::<String>()
        .into_bytes()
}

/// The files a side's clipboard last named to the other side in a `text/uri-list`: the only files
/// the other side may ask for.
#[derive(Debug, Default)]
pub struct Served(Mutex<Vec<PathBuf>>);

impl Served {
    /// Replaces the files named.
    pub fn name(&self, paths: Vec<PathBuf>) {
        *self.0.lock().unwrap() = paths;
    }

    /// Opens `path` for reading; `None` for one that was not named, cannot be opened or is no file, as a
    /// folder.
    pub fn open(&self, path: &Path) -> Option<File> {
        if !self.0.lock().unwrap().iter().any(|named| named == path) || !path.is_file() {
            return None;
        }
        File::open(path).ok()
    }
}

/// Copies the files that the other side's clipboard names, each under its name into a new directory in
/// `copies`, so that it replaces no other; where they are there. One that can't be copied is left out. A path
/// means a file of the other side alone: a file at that path here is this side's own, and the other side is
/// not to have it.
pub fn localize(peer: &Peer, paths: &[PathBuf], copies: &Path) -> Vec<PathBuf> {
    let copy = |path: &PathBuf| {
        std::fs::create_dir_all(copies)?;
        let directory = tempfile::Builder::new().prefix("").tempdir_in(copies)?;
        let name = path.file_name().ok_or(io::ErrorKind::InvalidFilename)?;
        peer.file(path, &mut File::create(directory.path().join(name))?)?;
        Ok::<_, io::Error>(directory.keep().join(name))
    };
    paths.iter().filter_map(|path| copy(path).ok()).collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use proptest::prelude::*;

    use super::*;

    /// A clipboard holding fixed data, which records the offers it receives. Its file is named by
    /// the first path and read from the second.
    struct Fixed {
        text: Vec<u8>,
        file: Option<(PathBuf, PathBuf)>,
        offers: Mutex<Vec<Vec<String>>>,
        outputs: Mutex<Vec<Vec<Output>>>,
    }

    impl Clipboard for Fixed {
        fn offered(&self, types: Vec<String>) {
            self.offers.lock().unwrap().push(types);
        }
        fn outputs(&self, outputs: Vec<Output>) {
            self.outputs.lock().unwrap().push(outputs);
        }
        fn data(&self, mime: &str) -> Option<Vec<u8>> {
            (mime == TEXT).then(|| self.text.clone())
        }
        fn file(&self, path: &Path) -> Option<File> {
            let (named, real) = self.file.as_ref()?;
            (path == named).then(|| File::open(real).ok())?
        }
    }

    fn fixed(text: &str, file: Option<(PathBuf, PathBuf)>) -> Arc<Fixed> {
        Arc::new(Fixed {
            text: text.into(),
            file,
            offers: Mutex::new(Vec::new()),
            outputs: Mutex::new(Vec::new()),
        })
    }

    /// Two peers over a socket pair: the Mac's and the guest's.
    fn pair(mac: Arc<Fixed>, guest: Arc<Fixed>) -> (Arc<Peer>, Arc<Peer>) {
        let (a, b) = UnixStream::pair().unwrap();
        (
            connect(a.try_clone().unwrap(), a, mac),
            connect(b.try_clone().unwrap(), b, guest),
        )
    }

    #[test]
    fn requests_cross_in_both_directions() {
        let (mac, guest) = pair(fixed("from the mac", None), fixed("from the guest", None));
        assert_eq!(guest.want(TEXT).unwrap(), b"from the mac");
        assert_eq!(mac.want(TEXT).unwrap(), b"from the guest");
        assert_eq!(mac.want(PNG).unwrap_err().kind(), io::ErrorKind::NotFound);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let guest = Arc::clone(&guest);
                thread::spawn(move || guest.want(TEXT).unwrap())
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap(), b"from the mac");
        }
    }

    #[test]
    fn offers_reach_the_other_side() {
        let guest_side = fixed("", None);
        let (mac, _guest) = pair(fixed("", None), Arc::clone(&guest_side));
        mac.offer(vec![TEXT.into(), PNG.into()]).unwrap();
        mac.want(TEXT).unwrap();
        assert_eq!(
            *guest_side.offers.lock().unwrap(),
            [vec![TEXT.to_owned(), PNG.to_owned()]]
        );
    }

    #[test]
    fn outputs_reach_the_mac() {
        let mac_side = fixed("", None);
        let (_mac, guest) = pair(Arc::clone(&mac_side), fixed("", None));
        let outputs = vec![Output {
            display: 1,
            x: -960,
            y: 0,
            width: 960,
            height: 600,
        }];
        guest.outputs(outputs.clone()).unwrap();
        guest.want(TEXT).unwrap();
        assert_eq!(*mac_side.outputs.lock().unwrap(), [outputs]);
    }

    #[test]
    fn files_are_copied_and_a_path_is_never_one_of_this_side_s_own() {
        let dir = tempfile::tempdir().unwrap();
        let own = dir.path().join("id_ed25519");
        std::fs::write(&own, "this side's").unwrap();
        let theirs = dir.path().join("theirs");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&theirs, &data).unwrap();
        let (_other, peer) = pair(fixed("", Some((own.clone(), theirs))), fixed("", None));

        let copies = dir.path().join("Downloads/clipboard");
        let named = [own.clone(), dir.path().join("gone"), own];
        let found = localize(&peer, &named, &copies);
        assert_eq!(found.len(), 2);
        assert_ne!(found[0], found[1]);
        for copy in found {
            assert!(copy.starts_with(&copies) && copy.ends_with("id_ed25519"));
            assert_eq!(std::fs::read(copy).unwrap(), data);
        }
        assert_eq!(std::fs::read_dir(copies).unwrap().count(), 2);
    }

    #[test]
    fn only_named_files_are_served() {
        let dir = tempfile::tempdir().unwrap();
        let (named, other) = (dir.path().join("named"), dir.path().join("other"));
        std::fs::write(&named, "named").unwrap();
        std::fs::write(&other, "other").unwrap();
        let served = Served::default();
        assert!(served.open(&named).is_none());
        served.name(vec![
            named.clone(),
            dir.path().join("missing"),
            dir.path().into(),
        ]);
        assert!(served.open(dir.path()).is_none());
        let mut text = String::new();
        served
            .open(&named)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "named");
        assert!(served.open(&other).is_none());
        assert!(served.open(&dir.path().join("missing")).is_none());
        assert!(served.open(&dir.path().join("sub/../named")).is_none());
        served.name(vec![other.clone()]);
        assert!(served.open(&named).is_none());
        assert!(served.open(&other).is_some());
    }

    #[test]
    fn a_closed_connection_fails_requests() {
        let (a, b) = UnixStream::pair().unwrap();
        let peer = connect(a.try_clone().unwrap(), a, fixed("", None));
        drop(b);
        peer.wait();
        assert!(peer.closed());
        assert!(peer.want(TEXT).is_err());
    }

    #[test]
    fn uri_lists() {
        let list = b"# comment\r\nfile:///home/scratch/a%20b.png\r\nhttps://example.com/\r\nfile:///tmp/c\n";
        let parsed = paths(list);
        assert_eq!(
            parsed,
            [
                PathBuf::from("/home/scratch/a b.png"),
                PathBuf::from("/tmp/c")
            ]
        );
        assert_eq!(
            uri_list(&parsed),
            b"file:///home/scratch/a%20b.png\r\nfile:///tmp/c\r\n"
        );
        assert_eq!(
            text_type(&["UTF8_STRING".into(), "text/plain".into()]),
            Some("text/plain")
        );
        assert_eq!(text_type(&[PNG.into()]), None);
    }

    #[test]
    fn data_nobody_asked_for_is_read_past() {
        // `Data` nobody asked for is dropped, and the stream stays at the next message.
        let (mut raw, b) = UnixStream::pair().unwrap();
        let guest_side = fixed("", None);
        let _guest = connect(b.try_clone().unwrap(), b, guest_side.clone());
        raw.write_all(b"{\"data\":{\"length\":5}}\nstray\"unavailable\"\n")
            .unwrap();
        raw.write_all(b"{\"offer\":{\"types\":[\"image/png\"]}}\n{\"want\":{\"mime\":\"x\"}}\n")
            .unwrap();
        let mut answer = String::new();
        BufReader::new(&raw).read_line(&mut answer).unwrap();
        assert_eq!(answer, "\"unavailable\"\n");
        assert_eq!(*guest_side.offers.lock().unwrap(), [vec![PNG.to_owned()]]);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// Whatever bytes a clipboard holds, line ends and braces among them, cross whole,
        /// and the connection carries the next request after them.
        #[test]
        fn data_crosses_whole(
            data in proptest::collection::vec(any::<u8>(), 0..2048),
            repeat in 1usize..400,
        ) {
            let data = data.repeat(repeat);
            let mac = Arc::new(Fixed {
                text: data.clone(),
                file: None,
                offers: Mutex::new(Vec::new()),
                outputs: Mutex::new(Vec::new()),
            });
            let (_mac, guest) = pair(mac, fixed("", None));
            prop_assert!(guest.want(TEXT).unwrap() == data);
            prop_assert_eq!(guest.want(PNG).unwrap_err().kind(), io::ErrorKind::NotFound);
            prop_assert!(guest.want(TEXT).unwrap() == data);
        }
    }

    proptest! {
        /// A list names the same files on the other side, whatever characters their names hold.
        /// A path with `.` or `..` in it does not: a URL has them resolved.
        #[test]
        fn a_uri_list_names_the_paths_it_was_made_from(
            names in proptest::collection::vec(
                proptest::collection::vec("[^/\0]{1,8}", 1..4),
                0..4,
            ),
        ) {
            let paths: Vec<PathBuf> = names
                .iter()
                .map(|names| Path::new("/").join(names.join("/")))
                .collect();
            prop_assume!(names.iter().flatten().all(|name| name != "." && name != ".."));
            prop_assert_eq!(super::paths(&uri_list(&paths)), paths);
        }
    }
}
