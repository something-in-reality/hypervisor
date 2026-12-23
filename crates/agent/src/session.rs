//! `hypervisor-agent session`: the guest's side of `hypervisor_core::clipboard`, in the user's
//! Wayland session.
//!
//! systemd's user manager starts one per vsock connection with the connection as standard input
//! and output. The agent is a clipboard manager through `ext-data-control-v1`: a selection another
//! client sets is offered to the Mac, and the Mac's offers become the selection, whose data is
//! fetched from the Mac when a client pastes it. It also tells the Mac where the compositor lays
//! out each display's output (`wl_output` and `xdg-output`), whenever that changes. It exits when
//! the connection ends.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use hypervisor_core::clipboard::{self, COPIES, Clipboard, Peer, Served, URI_LIST};
use hypervisor_core::input::Output;
use hypervisor_core::log;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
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
    // Without it no output's place is known, and the Mac places the pointer over the whole layout.
    let layout: Option<ZxdgOutputManagerV1> = globals.bind(&handle, 2..=3, ()).ok();
    let session = Arc::new(Session {
        device: manager.get_data_device(&seat, &handle, ()),
        manager,
        connection: connection.clone(),
        handle: handle.clone(),
        selection: Mutex::new(Selection::None),
        served: Served::default(),
        peer: OnceLock::new(),
        layout,
        outputs: Mutex::default(),
    });
    for global in globals.contents().clone_list() {
        if global.interface == WlOutput::interface().name {
            session.watch(globals.registry(), global.name, global.version);
        }
    }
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
    /// The files the last `text/uri-list` given to the Mac named.
    served: Served,
    peer: OnceLock<Arc<Peer>>,
    /// `xdg-output`, which gives each output's place in the layout.
    layout: Option<ZxdgOutputManagerV1>,
    /// The outputs, by their global's name.
    outputs: Mutex<Vec<Watched>>,
}

/// An output and what the compositor has said of it.
struct Watched {
    /// Its global's name in the registry.
    global: u32,
    output: WlOutput,
    place: Option<ZxdgOutputV1>,
    /// The display it is, from its model: the EDID's name, `<guest> <n>`.
    display: Option<usize>,
    position: Option<(i32, i32)>,
    size: Option<(i32, i32)>,
}

impl Session {
    fn peer(&self) -> &Peer {
        self.peer.get().expect("connected before any event")
    }

    /// Binds the output of global `global` and asks for its place.
    fn watch(&self, registry: &WlRegistry, global: u32, version: u32) {
        let output: WlOutput = registry.bind(global, version.min(4), &self.handle, global);
        let place = self
            .layout
            .as_ref()
            .map(|layout| layout.get_xdg_output(&output, &self.handle, global));
        self.outputs.lock().unwrap().push(Watched {
            global,
            output,
            place,
            display: None,
            position: None,
            size: None,
        });
    }

    /// Changes what is known of the output of global `global`.
    fn update(&self, global: u32, change: impl FnOnce(&mut Watched)) {
        if let Some(watched) = self
            .outputs
            .lock()
            .unwrap()
            .iter_mut()
            .find(|watched| watched.global == global)
        {
            change(watched);
        }
    }

    /// Tells the Mac the place of every display's output that has one.
    fn report(&self) {
        let outputs: Vec<Output> = self
            .outputs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|watched| {
                let ((x, y), (width, height)) = (watched.position?, watched.size?);
                Some(Output {
                    display: watched.display?,
                    x,
                    y,
                    width: u32::try_from(width).ok()?,
                    height: u32::try_from(height).ok()?,
                })
            })
            .collect();
        if let Some(peer) = self.peer.get() {
            let _ = peer.outputs(outputs);
        }
    }

    /// Writes the Mac's clipboard in `mime` to `to`. Files a `text/uri-list` names that the guest
    /// does not have at the same path are copied into `~/<COPIES>` first.
    fn paste(&self, mime: &str, to: OwnedFd) -> io::Result<()> {
        let data = self.peer().want(mime)?;
        let data = if mime == URI_LIST {
            let copies = std::env::home_dir().unwrap_or_default().join(COPIES);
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
            self.served.name(clipboard::paths(&data));
        }
        Some(data)
    }

    fn file(&self, path: &Path) -> Option<File> {
        self.served.open(path)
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
                        log!("paste of `{mime_type}` from the Mac: {error}");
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
    /// An output plugged in is watched; one unplugged is forgotten, and the rest reported.
    fn event(
        State(session): &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                session.watch(registry, name, version);
            }
            wl_registry::Event::GlobalRemove { name } => {
                let mut outputs = session.outputs.lock().unwrap();
                let Some(at) = outputs.iter().position(|watched| watched.global == name) else {
                    return;
                };
                let gone = outputs.remove(at);
                drop(outputs);
                if let Some(place) = gone.place {
                    place.destroy();
                }
                if gone.output.version() >= 3 {
                    gone.output.release();
                }
                session.report();
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, u32> for State {
    /// The model names the display; `done` ends a change, which is reported.
    fn event(
        State(session): &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Geometry { model, .. } => {
                let display = hypervisor_core::input::display_named(&model);
                session.update(*global, |watched| watched.display = display);
            }
            wl_output::Event::Done => session.report(),
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    /// The output's place in the layout, in logical pixels.
    fn event(
        State(session): &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                session.update(*global, |watched| watched.position = Some((x, y)));
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                session.update(*global, |watched| watched.size = Some((width, height)));
            }
            // Before version 3 a change ends here; from it, at the output's `done`.
            zxdg_output_v1::Event::Done => session.report(),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore ExtDataControlManagerV1);
delegate_noop!(State: ignore ZxdgOutputManagerV1);
