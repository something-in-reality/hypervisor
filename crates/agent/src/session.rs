//! `hypervisor-agent session`: the guest's side of `hypervisor_core::clipboard`, in the user's
//! Wayland session.
//!
//! systemd's user manager starts one per vsock connection with the connection as standard input
//! and output. The agent is a clipboard manager through `ext-data-control-v1`: a selection another
//! client sets is offered to the Mac, and the Mac's offers become the selection, whose data is
//! fetched from the Mac when a client pastes it. It exits when the connection ends.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use hypervisor_core::clipboard::{self, Clipboard, Peer, URI_LIST};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

pub fn run() -> io::Result<()> {
    let connection = Connection::connect_to_env().map_err(io::Error::other)?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&connection).map_err(io::Error::other)?;
    let handle = queue.handle();
    let manager: ExtDataControlManagerV1 = globals
        .bind(&handle, 1..=1, ())
        .map_err(|error| io::Error::other(format!("`ext_data_control_manager_v1`: {error}")))?;
    let seat: WlSeat = globals.bind(&handle, 1..=1, ()).map_err(io::Error::other)?;
    let session = Arc::new(Session {
        device: manager.get_data_device(&seat, &handle, ()),
        manager,
        connection: connection.clone(),
        handle,
        selection: Mutex::new(Selection::None),
        served: Mutex::new(Vec::new()),
        peer: OnceLock::new(),
    });
    let peer = clipboard::connect(io::stdin(), io::stdout(), session.clone());
    let _ = session.peer.set(Arc::clone(&peer));
    let mut state = State(Arc::clone(&session));
    thread::spawn(move || {
        loop {
            if queue.blocking_dispatch(&mut state).is_err() {
                std::process::exit(1);
            }
        }
    });
    peer.wait();
    Ok(())
}

/// The Wayland event queue's state.
struct State(Arc<Session>);

/// Who holds the selection.
enum Selection {
    None,
    /// Another client; its offer.
    Guest(ExtDataControlOfferV1),
    /// The agent, with the Mac's clipboard.
    Mac(ExtDataControlSourceV1),
}

/// The session's clipboard as the Mac reaches it.
struct Session {
    connection: Connection,
    handle: QueueHandle<State>,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
    selection: Mutex<Selection>,
    /// The files the last `text/uri-list` given to the Mac named: the files it may ask for.
    served: Mutex<Vec<PathBuf>>,
    peer: OnceLock<Arc<Peer>>,
}

impl Session {
    fn peer(&self) -> &Peer {
        self.peer.get().expect("connected before any event")
    }

    /// Writes the Mac's clipboard in `mime` to `to`. Files a `text/uri-list` names that the guest
    /// does not have at the same path are copied into `~/Downloads/clipboard` first.
    fn paste(&self, mime: &str, to: OwnedFd) -> io::Result<()> {
        let data = self.peer().want(mime)?;
        let data = if mime == URI_LIST {
            let copies = std::env::home_dir()
                .unwrap_or_default()
                .join("Downloads/clipboard");
            clipboard::uri_list(&clipboard::localize(
                self.peer(),
                &clipboard::paths(&data),
                &copies,
            ))
        } else {
            data
        };
        File::from(to).write_all(&data)
    }
}

impl Clipboard for Session {
    /// Makes the Mac's clipboard the selection.
    fn offered(&self, types: Vec<String>) {
        let source = self.manager.create_data_source(&self.handle, ());
        for mime in types {
            source.offer(mime);
        }
        let previous = std::mem::replace(
            &mut *self.selection.lock().unwrap(),
            Selection::Mac(source.clone()),
        );
        if let Selection::Guest(offer) = previous {
            offer.destroy();
        }
        self.device.set_selection(Some(&source));
        let _ = self.connection.flush();
    }

    /// Reads another client's selection in `mime` through a pipe.
    fn data(&self, mime: &str) -> Option<Vec<u8>> {
        let (mut reader, writer) = io::pipe().ok()?;
        match &*self.selection.lock().unwrap() {
            Selection::Guest(offer) => offer.receive(mime.to_owned(), writer.as_fd()),
            Selection::None | Selection::Mac(_) => return None,
        }
        self.connection.flush().ok()?;
        drop(writer);
        let mut data = Vec::new();
        reader.read_to_end(&mut data).ok()?;
        if mime == URI_LIST {
            *self.served.lock().unwrap() = clipboard::paths(&data);
        }
        Some(data)
    }

    fn file(&self, path: &Path) -> Option<File> {
        let served = self.served.lock().unwrap();
        served
            .iter()
            .any(|served| served == path)
            .then(|| File::open(path).ok())?
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(
        State(session): &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::Selection { id: Some(offer) } => {
                let mut selection = session.selection.lock().unwrap();
                if matches!(*selection, Selection::Mac(_)) {
                    // The agent's own selection, set from the Mac's clipboard.
                    offer.destroy();
                    return;
                }
                let types = offer
                    .data::<Mutex<Vec<String>>>()
                    .map(|types| types.lock().unwrap().clone())
                    .unwrap_or_default();
                if let Selection::Guest(previous) =
                    std::mem::replace(&mut *selection, Selection::Guest(offer))
                {
                    previous.destroy();
                }
                drop(selection);
                let _ = session.peer().offer(types);
            }
            ext_data_control_device_v1::Event::Selection { id: None } => {
                if let Selection::Guest(previous) =
                    std::mem::replace(&mut *session.selection.lock().unwrap(), Selection::None)
                {
                    previous.destroy();
                }
            }
            ext_data_control_device_v1::Event::PrimarySelection { id: Some(offer) } => {
                offer.destroy();
            }
            ext_data_control_device_v1::Event::Finished => std::process::exit(1),
            _ => {}
        }
    }

    event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, Mutex::new(Vec::<String>::new())),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, Mutex<Vec<String>>> for State {
    fn event(
        _: &mut Self,
        _: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        types: &Mutex<Vec<String>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            types.lock().unwrap().push(mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, ()> for State {
    fn event(
        State(session): &mut Self,
        source: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                let session = Arc::clone(session);
                thread::spawn(move || {
                    if let Err(error) = session.paste(&mime_type, fd) {
                        eprintln!("paste of `{mime_type}` from the Mac: {error}");
                    }
                });
            }
            ext_data_control_source_v1::Event::Cancelled => {
                let mut selection = session.selection.lock().unwrap();
                if matches!(&*selection, Selection::Mac(current) if current == source) {
                    *selection = Selection::None;
                }
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ExtDataControlManagerV1);
