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
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

use hypervisor_core::clipboard::{self, COPIES, Clipboard, Contents, Kind, Peer};
use hypervisor_core::input::Output;
use hypervisor_core::log;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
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
        peer: OnceLock::new(),
        layout,
        outputs: Mutex::default(),
    });
    for global in globals.contents().clone_list() {
        if global.interface == WlOutput::interface().name {
            session.watch(globals.registry(), global.name, global.version);
        }
    }
    let peer = {
        let copies = std::env::home_dir().unwrap_or_default().join(COPIES);
        clipboard::connect(io::stdin(), io::stdout(), session.clone(), copies)
    };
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

/// How long a client may leave the agent waiting for more of its selection.
const SILENCE: Timespec = Timespec {
    tv_sec: 5,
    tv_nsec: 0,
};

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

    /// Writes the Mac's clipboard in `mime` to `to`.
    fn paste(&self, mime: &str, to: OwnedFd) -> io::Result<()> {
        let contents = self.peer().read(&kinds(&[mime.to_owned()]), || u64::MAX)?;
        let data = match contents {
            Contents {
                text: Some(text), ..
            } => text.into_bytes(),
            Contents { png: Some(png), .. } => png,
            Contents { files, .. } => uri_list(&files).into_bytes(),
        };
        File::from(to).write_all(&data)
    }

    /// Another client's selection, as the MIME type that `wanted` chooses of its types; `None` if the client gives
    /// nothing for [`SILENCE`].
    fn selected(&self, wanted: impl FnOnce(&[String]) -> Option<&str>) -> Option<Vec<u8>> {
        let (mut reader, writer) = io::pipe().ok()?;
        match &*self.selection.lock().unwrap() {
            Selection::Guest(offer) => {
                let types = offer.data::<Mutex<Vec<String>>>()?.lock().unwrap();
                offer.receive(wanted(&types)?.to_owned(), writer.as_fd());
            }
            Selection::None | Selection::Mac(_) => return None,
        }
        self.connection.flush().ok()?;
        drop(writer);
        let mut data = Vec::new();
        let mut part = vec![0; 64 << 10];
        loop {
            let mut ready = [PollFd::new(&reader, PollFlags::IN)];
            if poll(&mut ready, Some(&SILENCE)).ok()? == 0 {
                return None;
            }
            match reader.read(&mut part).ok()? {
                0 => return Some(data),
                length => data.extend_from_slice(&part[..length]),
            }
        }
    }
}

impl Clipboard for Session {
    /// Makes the Mac's clipboard the selection.
    fn offered(&self, _: &Peer, kinds: Vec<Kind>) {
        let source = self.manager.create_data_source(&self.handle, ());
        for kind in kinds {
            source.offer(types(kind)[0].to_owned());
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

    fn read(&self, kind: Kind) -> Contents {
        let data = self.selected(|offered| {
            let offered = |mime: &&str| offered.iter().any(|offered| offered == mime);
            types(kind).iter().copied().find(offered)
        });
        let mut contents = Contents::default();
        match kind {
            Kind::Text => contents.text = data.and_then(|text| String::from_utf8(text).ok()),
            Kind::Png => contents.png = data,
            Kind::Files => contents.files = data.map_or_else(Vec::new, |list| paths(&list)),
        }
        contents
    }
}

/// The MIME types that a Wayland client may offer a kind of content under, the agent's own first.
fn types(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Text => &[
            "text/plain;charset=utf-8",
            "text/plain",
            "UTF8_STRING",
            "STRING",
        ],
        Kind::Png => &["image/png"],
        Kind::Files => &["text/uri-list"],
    }
}

/// The kinds of content among the MIME types `offered`.
fn kinds(offered: &[String]) -> Vec<Kind> {
    let has = |kind: &Kind| {
        types(*kind)
            .iter()
            .any(|mime| offered.iter().any(|offered| offered == mime))
    };
    [Kind::Text, Kind::Png, Kind::Files]
        .into_iter()
        .filter(has)
        .collect()
}

/// The local files that a `text/uri-list` names; other URIs and comments are skipped.
fn paths(uri_list: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(uri_list)
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| url::Url::parse(line.trim()).ok()?.to_file_path().ok())
        .collect()
}

/// A `text/uri-list` of `paths`, each line ended by CRLF.
fn uri_list(paths: &[PathBuf]) -> String {
    let urls = paths
        .iter()
        .filter_map(|path| url::Url::from_file_path(path).ok());
    urls.map(|url| format!("{url}\r\n")).collect()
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
                let _ = session.peer().offer(kinds(&types));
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// A list names the files that it was made from, whatever characters their names hold.
        #[test]
        fn a_uri_list_names_the_paths_it_was_made_from(
            names in proptest::collection::vec(proptest::collection::vec("[^/\0]{1,8}", 1..4), 0..4),
        ) {
            prop_assume!(names.iter().flatten().all(|name| name != "." && name != ".."));
            let paths: Vec<PathBuf> =
                names.iter().map(|names| PathBuf::from(format!("/{}", names.join("/")))).collect();
            prop_assert_eq!(super::paths(uri_list(&paths).as_bytes()), paths);
        }
    }

    #[test]
    fn a_uri_list_names_only_local_files() {
        let list = b"# file:///no\r\nfile:///tmp/a%20b\r\nhttps://example.org/\r\nfile:///tmp/c\n";
        assert_eq!(
            paths(list),
            [PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")]
        );
    }
}
