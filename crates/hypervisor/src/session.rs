//! The guest's session on the Mac: the session agent's connection (`hypervisor_core::clipboard`,
//! vsock port 1026), which joins the pasteboard to the guest's clipboard and reports where the
//! guest's compositor lays out its displays.
//!
//! The guest's selection is copied to the pasteboard as soon as the agent offers it; the
//! pasteboard's contents go to the guest when a guest client pastes them. Without the pasteboard
//! (outside the login session) the clipboard is off and the layout still comes.

use std::fs::File;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use hypervisor_core::clipboard::{self, COPIES, Clipboard, Contents, Kind, Peer};
use hypervisor_core::input::Output;
use hypervisor_core::log;
use vz::Machine;
use vz::pasteboard::Pasteboard;

use crate::room;

/// The pasteboard and the session agent's connection, when there is one.
pub struct Session {
    mac: Arc<Mac>,
    /// Ends the connection when dropped.
    connection: Option<vz::Connection>,
}

/// The Mac's side, as the guest reaches it.
struct Mac {
    /// The pasteboard; none while the clipboard is off.
    pasteboard: Option<Pasteboard>,
    /// Takes the guest's layout of its displays.
    outputs: Box<dyn Fn(Vec<Output>) + Send + Sync>,
    peer: Mutex<Option<Arc<Peer>>>,
    /// `~/<COPIES>`, where the guest's files are copied.
    copies: PathBuf,
}

impl Session {
    /// The session, its clipboard on the pasteboard if the process is in the login session, which has it.
    /// `outputs` takes the guest's layout of its displays whenever the guest reports it.
    pub fn new(home: &Path, outputs: impl Fn(Vec<Output>) + Send + Sync + 'static) -> Session {
        let owner = Arc::new(OnceLock::<Weak<Mac>>::new());
        let pasteboard = Pasteboard::open({
            let owner = Arc::clone(&owner);
            move |kinds| {
                if let Some(mac) = owner.get().and_then(Weak::upgrade) {
                    mac.offer(kinds);
                }
            }
        });
        if pasteboard.is_none() {
            log!("no pasteboard outside the login session: the clipboard is off");
        }
        let mac = Arc::new(Mac {
            pasteboard,
            outputs: Box::new(outputs),
            peer: Mutex::new(None),
            copies: home.join(COPIES),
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
        let peer = clipboard::connect(
            File::from(reader),
            File::from(writer),
            self.mac.clone(),
            self.mac.copies.clone(),
        );
        *self.mac.peer.lock().unwrap() = Some(peer);
        self.connection = Some(connection);
        log!("the guest's session is connected");
        // Off the tick: the pasteboard's thread may be waiting for the owner to allow a paste.
        let mac = Arc::clone(&self.mac);
        std::thread::spawn(move || {
            if let Some(pasteboard) = &mac.pasteboard {
                mac.offer(pasteboard.kinds());
            }
        });
    }
}

impl Mac {
    fn peer(&self) -> Option<Arc<Peer>> {
        self.peer.lock().unwrap().clone()
    }

    /// Offers the pasteboard's contents to the guest.
    fn offer(&self, kinds: Vec<Kind>) {
        if let Some(peer) = self.peer()
            && !kinds.is_empty()
        {
            let _ = peer.offer(kinds);
        }
    }
}

impl Clipboard for Mac {
    /// Copies the guest's selection to the pasteboard.
    fn offered(&self, peer: &Peer, kinds: Vec<Kind>) {
        let Some(pasteboard) = &self.pasteboard else {
            return;
        };
        match peer.read(&kinds, || room::beside(&self.copies)) {
            Ok(contents) if contents != Contents::default() => pasteboard.write(contents),
            Ok(_) => {}
            Err(error) => log!("the guest's clipboard was not copied: {error}"),
        }
    }

    fn read(&self, kind: Kind) -> Contents {
        let pasteboard = self.pasteboard.as_ref();
        pasteboard.map_or_else(Contents::default, |pasteboard| pasteboard.read(kind))
    }

    fn outputs(&self, outputs: Vec<Output>) {
        (self.outputs)(outputs);
    }
}
