//! The Mac's pasteboard as a guest's clipboard reaches it: text, PNG images and file URLs.

use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2::{ClassType, msg_send};
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardType, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString, NSURL, ns_string};

/// How often the pasteboard's `changeCount` is read.
const POLL: Duration = Duration::from_millis(200);

/// The name of a scratch app's pasteboard.
const SCRATCH: &str = "local.hypervisor.scratch";

/// A kind of content the pasteboard holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `public.utf8-plain-text`
    Text,
    /// `public.png`
    Png,
    /// `public.file-url`, one item per file.
    Files,
}

/// Contents of the pasteboard.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Contents {
    pub text: Option<String>,
    pub png: Option<Vec<u8>>,
    pub files: Vec<PathBuf>,
}

enum Request {
    Kinds(Sender<Vec<Kind>>),
    Read(Kind, Sender<Contents>),
    Write(Contents),
}

/// A pasteboard, used only on a thread of its own, which also watches its `changeCount`.
pub struct Pasteboard {
    requests: Sender<Request>,
}

impl Pasteboard {
    /// Opens the general pasteboard, or a scratch app's own ([`crate::scratch`]), on a thread of its own;
    /// `None` outside the login session, where there is no pasteboard.
    ///
    /// `changed` is called on that thread with the kinds the pasteboard holds each time another
    /// process changes it; a change written through `write` is not reported.
    pub fn open(changed: impl Fn(Vec<Kind>) + Send + 'static) -> Option<Pasteboard> {
        let (requests, queue) = mpsc::channel();
        let (opened, open) = mpsc::channel();
        thread::spawn(move || {
            let pasteboard = match crate::scratch() {
                true => Some(NSPasteboard::pasteboardWithName(ns_string!(SCRATCH))),
                false => general(),
            };
            let Some(pasteboard) = pasteboard else {
                let _ = opened.send(false);
                return;
            };
            let _ = opened.send(true);
            let mut seen = pasteboard.changeCount();
            loop {
                let request = match queue.recv_timeout(POLL) {
                    Ok(request) => Some(request),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                autoreleasepool(|_| {
                    match request {
                        Some(Request::Kinds(answer)) => drop(answer.send(kinds(&pasteboard))),
                        Some(Request::Read(kind, answer)) => {
                            drop(answer.send(read(&pasteboard, kind)))
                        }
                        Some(Request::Write(contents)) => {
                            write(&pasteboard, &contents);
                            seen = pasteboard.changeCount();
                        }
                        None => {}
                    }
                    let count = pasteboard.changeCount();
                    if count != seen {
                        seen = count;
                        changed(kinds(&pasteboard));
                    }
                });
            }
        });
        open.recv()
            .unwrap_or(false)
            .then_some(Pasteboard { requests })
    }

    /// The kinds the pasteboard holds.
    pub fn kinds(&self) -> Vec<Kind> {
        let (answer, receiver) = mpsc::channel();
        let _ = self.requests.send(Request::Kinds(answer));
        receiver.recv().unwrap_or_default()
    }

    /// The pasteboard's content of one kind; the rest of `Contents` stays empty.
    pub fn read(&self, kind: Kind) -> Contents {
        let (answer, receiver) = mpsc::channel();
        let _ = self.requests.send(Request::Read(kind, answer));
        receiver.recv().unwrap_or_default()
    }

    /// Replaces the pasteboard's contents: one item with the text and the image, and one item per
    /// file.
    pub fn write(&self, contents: Contents) {
        let _ = self.requests.send(Request::Write(contents));
    }
}

/// The general pasteboard; AppKit gives none outside the login session.
#[expect(
    unsafe_code,
    reason = "NSPasteboard's class method, whose nil result outside the login session the \
              bindings' non-optional return type does not allow for"
)]
fn general() -> Option<Retained<NSPasteboard>> {
    unsafe { msg_send![NSPasteboard::class(), generalPasteboard] }
}

/// AppKit's type for a kind.
#[expect(
    unsafe_code,
    reason = "AppKit's pasteboard type constants are initialised before any code runs"
)]
fn type_of(kind: Kind) -> &'static NSPasteboardType {
    unsafe {
        match kind {
            Kind::Text => NSPasteboardTypeString,
            Kind::Png => NSPasteboardTypePNG,
            Kind::Files => NSPasteboardTypeFileURL,
        }
    }
}

fn kinds(pasteboard: &NSPasteboard) -> Vec<Kind> {
    let types = pasteboard
        .types()
        .map(|types| types.to_vec())
        .unwrap_or_default();
    [Kind::Text, Kind::Png, Kind::Files]
        .into_iter()
        .filter(|kind| types.iter().any(|t| **t == *type_of(*kind)))
        .collect()
}

fn read(pasteboard: &NSPasteboard, kind: Kind) -> Contents {
    let mut contents = Contents::default();
    match kind {
        Kind::Text => {
            contents.text = pasteboard
                .stringForType(type_of(kind))
                .map(|text| text.to_string());
        }
        Kind::Png => {
            contents.png = pasteboard
                .dataForType(type_of(kind))
                .map(|data| data.to_vec())
        }
        Kind::Files => {
            contents.files = pasteboard
                .pasteboardItems()
                .map(|items| items.to_vec())
                .unwrap_or_default()
                .iter()
                .filter_map(|item| {
                    let url = NSURL::URLWithString(&*item.stringForType(type_of(kind))?)?;
                    url.to_file_path()
                })
                .collect();
        }
    }
    contents
}

fn write(pasteboard: &NSPasteboard, contents: &Contents) {
    pasteboard.clearContents();
    let first = NSPasteboardItem::new();
    if let Some(text) = &contents.text {
        first.setString_forType(&NSString::from_str(text), type_of(Kind::Text));
    }
    if let Some(png) = &contents.png {
        first.setData_forType(&NSData::with_bytes(png), type_of(Kind::Png));
    }
    let mut items = vec![first];
    let urls = contents
        .files
        .iter()
        .filter_map(|path| NSURL::from_file_path(path)?.absoluteString());
    for (index, url) in urls.enumerate() {
        if index > 0 {
            items.push(NSPasteboardItem::new());
        }
        items[index].setString_forType(&url, type_of(Kind::Files));
    }
    let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .into_iter()
        .map(ProtocolObject::from_retained)
        .collect();
    pasteboard.writeObjects(&NSArray::from_retained_slice(&objects));
}
