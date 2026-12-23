//! The guest's session on the Mac: the session agent's connection (`hypervisor_core::clipboard`,
//! vsock port 1026), which joins the pasteboard to the guest's clipboard and reports where the
//! guest's compositor lays out its displays.
//!
//! The guest's selection is copied to the pasteboard as soon as the agent offers it; the
//! pasteboard's contents go to the guest when a guest client pastes them. Without the pasteboard
//! (a scratch app, or outside the login session) the clipboard is off and the layout still comes.

use std::fs::File;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use hypervisor_core::clipboard::{self, COPIES, PNG, Peer, Served, TEXT, URI_LIST};
use hypervisor_core::input::Output;
use hypervisor_core::log;
use vz::Machine;
use vz::pasteboard::{Contents, Kind, Pasteboard};

/// The pasteboard and the session agent's connection, when there is one.
pub struct Session {
    mac: Arc<Mac>,
    /// Ends the connection when dropped.
    connection: Option<vz::Connection>,
}

/// The Mac's side, as the guest reaches it.
struct Mac {
    this: Weak<Mac>,
    /// The pasteboard; none while the clipboard is off.
    pasteboard: Option<Pasteboard>,
    /// Takes the guest's layout of its displays.
    outputs: Box<dyn Fn(Vec<Output>) + Send + Sync>,
    peer: Mutex<Option<Arc<Peer>>>,
    /// The files the last `text/uri-list` given to the guest named.
    served: Served,
    /// `~/<COPIES>`, where the guest's files the Mac cannot see are copied.
    copies: PathBuf,
    /// Held while a guest selection is copied to the pasteboard, so copies land in order.
    copying: Mutex<()>,
}

/// The MIME type a kind is offered under.
fn mime(kind: Kind) -> &'static str {
    match kind {
        Kind::Text => TEXT,
        Kind::Png => PNG,
        Kind::Files => URI_LIST,
    }
}

impl Session {
    /// The session, its clipboard on the general pasteboard when `clipboard` asks for it and the
    /// process is in the login session, which has the pasteboard. `outputs` takes the guest's
    /// layout of its displays whenever the guest reports it.
    pub fn new(
        home: &Path,
        clipboard: bool,
        outputs: impl Fn(Vec<Output>) + Send + Sync + 'static,
    ) -> Session {
        let owner = Arc::new(OnceLock::<Weak<Mac>>::new());
        let pasteboard = clipboard
            .then(|| {
                let owner = Arc::clone(&owner);
                Pasteboard::open(move |kinds| {
                    if let Some(mac) = owner.get().and_then(Weak::upgrade) {
                        mac.offer(&kinds);
                    }
                })
            })
            .flatten();
        if clipboard && pasteboard.is_none() {
            log!("no pasteboard outside the login session: the clipboard is off");
        }
        let mac = Arc::new_cyclic(|this| Mac {
            this: this.clone(),
            pasteboard,
            outputs: Box::new(outputs),
            peer: Mutex::new(None),
            served: Served::default(),
            copies: home.join(COPIES),
            copying: Mutex::new(()),
        });
        let _ = owner.set(Arc::downgrade(&mac));
        Session {
            mac,
            connection: None,
        }
    }

    /// Connects to the session agent when there is no connection, and offers it the pasteboard.
    /// Called on the tick: it waits at most for the vsock connection (5 s).
    pub fn connect(&mut self, machine: &Machine) {
        let connected = self.mac.peer().is_some_and(|peer| !peer.closed());
        if connected {
            return;
        }
        if self.connection.take().is_some() {
            log!("the guest's session is disconnected");
        }
        let Ok(connection) = machine.connect(clipboard::PORT) else {
            return;
        };
        let Ok(reader) = connection.as_fd().try_clone_to_owned() else {
            return;
        };
        let Ok(writer) = reader.try_clone() else {
            return;
        };
        let peer = clipboard::connect(File::from(reader), File::from(writer), self.mac.clone());
        *self.mac.peer.lock().unwrap() = Some(peer);
        self.connection = Some(connection);
        log!("the guest's session is connected");
        // Off the tick: the pasteboard's thread may be waiting for the owner to allow a paste.
        let mac = Arc::clone(&self.mac);
        std::thread::spawn(move || {
            if let Some(pasteboard) = &mac.pasteboard {
                mac.offer(&pasteboard.kinds());
            }
        });
    }
}

impl Mac {
    fn peer(&self) -> Option<Arc<Peer>> {
        self.peer.lock().unwrap().clone()
    }

    /// Offers the pasteboard's kinds to the guest.
    fn offer(&self, kinds: &[Kind]) {
        if let Some(peer) = self.peer()
            && !kinds.is_empty()
        {
            let _ = peer.offer(kinds.iter().map(|kind| mime(*kind).to_owned()).collect());
        }
    }

    /// Copies the guest's selection to the pasteboard: its text, its PNG image, and its files,
    /// each at the same path when the Mac has a file there, else copied.
    fn copy(&self, types: &[String]) -> std::io::Result<()> {
        let (Some(peer), Some(pasteboard)) = (self.peer(), &self.pasteboard) else {
            return Ok(());
        };
        let _copying = self.copying.lock().unwrap();
        let has = |mime: &str| types.iter().any(|offered| offered == mime);
        let mut contents = Contents::default();
        if let Some(text) = clipboard::text_type(types) {
            contents.text = String::from_utf8(peer.want(text)?).ok();
        }
        if has(PNG) {
            contents.png = Some(peer.want(PNG)?);
        }
        if has(URI_LIST) {
            let paths = clipboard::paths(&peer.want(URI_LIST)?);
            contents.files = clipboard::localize(&peer, &paths, &self.copies);
        }
        if contents != Contents::default() {
            pasteboard.write(contents);
        }
        Ok(())
    }
}

impl clipboard::Clipboard for Mac {
    fn offered(&self, types: Vec<String>) {
        let Some(mac) = self.this.upgrade() else {
            return;
        };
        std::thread::spawn(move || {
            if let Err(error) = mac.copy(&types) {
                log!("the guest's clipboard was not copied: {error}");
            }
        });
    }

    fn data(&self, mime: &str) -> Option<Vec<u8>> {
        let pasteboard = self.pasteboard.as_ref()?;
        match mime {
            URI_LIST => {
                let files = pasteboard.read(Kind::Files).files;
                let list = clipboard::uri_list(&files);
                self.served.name(files);
                Some(list)
            }
            PNG => pasteboard.read(Kind::Png).png,
            _ if clipboard::text_type(&[mime.to_owned()]).is_some() => {
                pasteboard.read(Kind::Text).text.map(String::into_bytes)
            }
            _ => None,
        }
    }

    fn file(&self, path: &Path) -> Option<File> {
        self.served.open(path)
    }

    fn outputs(&self, outputs: Vec<Output>) {
        (self.outputs)(outputs);
    }
}
