//! What the hypervisor needs of macOS: a guest's machine, its displays, the app that shows them, and
//! the pasteboard. The crate is empty off macOS.
#![cfg(target_os = "macos")]

mod app;
mod custom;
mod display;
mod gpu;
pub mod pasteboard;
mod qos;

pub use app::{App, alert, quit, run};
pub use display::{Screens, Unopened};
pub use gpu::Gpu;

use std::fs;
use std::io;
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_core::config::{Hardware, Host};
use hypervisor_core::protocol::{Battery, Power};
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFBoolean, CFNumber, CFString, CFType};
use objc2_foundation::{
    NSActivityOptions, NSArray, NSBundle, NSData, NSError, NSFileHandle, NSObject,
    NSObjectProtocol, NSProcessInfo, NSString, NSURL,
};
use objc2_io_kit::{
    IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription,
    IOPSGetProvidingPowerSourceType,
};
use objc2_virtualization::*;

/// Why something that the Mac was asked for failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A Virtualization.framework error, with the operation that raised it.
    #[error("{operation}: {message}")]
    Framework {
        operation: &'static str,
        message: String,
    },
    /// An operation on the file at `path` failed.
    #[error("`{path}`")]
    File {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// What this Mac can give a guest.
#[expect(unsafe_code, reason = "a class property without preconditions")]
pub fn host() -> Host {
    let process = NSProcessInfo::processInfo();
    Host {
        cpus: process.processorCount(),
        memory: process.physicalMemory(),
        maximum_guest_memory: unsafe { VZVirtualMachineConfiguration::maximumAllowedMemorySize() },
    }
}

/// Asks the user for the microphone, unless they have answered. A guest's first capture would wait
/// for the answer, and its sound device with it.
#[expect(
    unsafe_code,
    reason = "AVFoundation's media type constant and class methods; the block is copied by the call"
)]
fn request_microphone() {
    unsafe {
        let Some(audio) = AVMediaTypeAudio else {
            return;
        };
        if AVCaptureDevice::authorizationStatusForMediaType(audio)
            == AVAuthorizationStatus::NotDetermined
        {
            AVCaptureDevice::requestAccessForMediaType_completionHandler(
                audio,
                &RcBlock::new(|_granted: Bool| {}),
            );
        }
    }
}

/// The Mac's power source and battery.
#[expect(
    unsafe_code,
    reason = "IOKit power source calls given the snapshot and the sources it lists; the \
              descriptions are dictionaries of strings to property list values"
)]
pub fn power() -> Power {
    let Some(info) = IOPSCopyPowerSourcesInfo() else {
        return Power {
            ac: true,
            battery: None,
        };
    };
    let ac = unsafe { IOPSGetProvidingPowerSourceType(Some(&info)) }
        .is_some_and(|source| source.to_string() == "AC Power");
    let sources = unsafe { IOPSCopyPowerSourcesList(Some(&info)) };
    let battery = sources
        .iter()
        .flat_map(|sources| unsafe { sources.cast_unchecked::<CFType>() }.iter())
        .find_map(|source| {
            let description = unsafe { IOPSGetPowerSourceDescription(Some(&info), Some(&source)) }?;
            let description = unsafe { description.cast_unchecked::<CFString, CFType>() };
            let value = |key: &'static str| description.get(&CFString::from_static_str(key));
            let number = |key| value(key)?.downcast_ref::<CFNumber>()?.as_i64();
            let flag = |key| {
                value(key)
                    .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
                    .unwrap_or(false)
            };
            let kind = value("Type")?;
            (kind.downcast_ref::<CFString>()?.to_string() == "InternalBattery").then_some(())?;
            Some(Battery::new(
                number("Current Capacity")?,
                number("Max Capacity")?,
                flag("Is Charging"),
                flag("Is Charged"),
                ac,
            ))
        });
    Power { ac, battery }
}

/// The guest's serial console.
pub struct Serial {
    /// What the guest reads.
    pub input: OwnedFd,
    /// Where it writes.
    pub output: OwnedFd,
}

/// Why a machine stopped by itself.
#[derive(Debug)]
pub enum Stopped {
    /// The guest powered off.
    Guest,
    /// The machine failed.
    Error(String),
}

/// The files of a guest that its machine uses.
pub struct Files {
    /// A raw disk image.
    pub disk: PathBuf,
    /// Made anew at each start.
    pub efi_variables: PathBuf,
    /// Made if it is missing.
    pub machine_identifier: PathBuf,
}

/// A started machine. Every method blocks until Virtualization.framework has answered.
pub struct Machine {
    queue: DispatchRetained<DispatchQueue>,
    /// Released on `queue` when the machine is dropped.
    objects: ManuallyDrop<Arc<OnQueue<Objects>>>,
}

/// The machine and its delegate, which the machine holds weakly.
struct Objects {
    machine: Retained<VZVirtualMachine>,
    _delegate: Retained<Delegate>,
    /// Keeps the Mac from idle sleep, and macOS from slowing the app down in the background.
    _awake: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

/// A value that is only touched on the machine's serial queue.
///
/// It is `Send` and `Sync` whatever it holds, so every use must keep the rule itself: the value
/// is built before any other thread can reach it, then read, called and dropped only inside
/// blocks submitted to the queue.
struct OnQueue<T>(T);

#[expect(
    unsafe_code,
    reason = "the value moves between threads but is used only on the machine's serial queue"
)]
unsafe impl<T> Send for OnQueue<T> {}
#[expect(
    unsafe_code,
    reason = "the value is shared between threads but is used only on the machine's serial queue"
)]
unsafe impl<T> Sync for OnQueue<T> {}

impl<T> OnQueue<T> {
    fn into_inner(self) -> T {
        self.0
    }
}

#[expect(
    unsafe_code,
    reason = "a subclass of NSObject, without `Drop`, implementing VZVirtualMachineDelegate's signatures"
)]
mod delegate {
    use super::*;

    define_class!(
        /// Reports to `stopped` when the machine stops by itself. Its methods run on the
        /// machine's queue.
        #[unsafe(super(NSObject))]
        #[ivars = Arc<dyn Fn(Stopped) + Send + Sync>]
        pub(super) struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl VZVirtualMachineDelegate for Delegate {
            #[unsafe(method(guestDidStopVirtualMachine:))]
            fn guest_did_stop(&self, _machine: &VZVirtualMachine) {
                (self.ivars())(Stopped::Guest);
            }

            #[unsafe(method(virtualMachine:didStopWithError:))]
            fn did_stop_with_error(&self, _machine: &VZVirtualMachine, error: &NSError) {
                (self.ivars())(Stopped::Error(message(error)));
            }
        }
    );

    impl Delegate {
        pub(super) fn new(stopped: Arc<dyn Fn(Stopped) + Send + Sync>) -> Retained<Self> {
            unsafe { msg_send![super(Self::alloc().set_ivars(stopped)), init] }
        }
    }
}
use delegate::Delegate;

impl Machine {
    /// Boots a machine. `stopped` is called once, if the machine stops by itself. The machine before
    /// it is gone, and [`Gpu::clear`] was called since.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn start(
        hardware: &Hardware,
        files: &Files,
        serial: Serial,
        gpu: &Gpu,
        stopped: impl Fn(Stopped) + Send + Sync + 'static,
    ) -> Result<Machine, Error> {
        if hardware.sound.input {
            request_microphone();
        }
        let configuration = configuration(hardware, files, serial, gpu)?;
        let delegate = Delegate::new(Arc::new(stopped));
        let queue = DispatchQueue::new("hypervisor.machine", DispatchQueueAttr::SERIAL);
        let (sender, receiver) = mpsc::channel();
        let parts = OnQueue((configuration, delegate, queue.clone()));
        queue.exec_async(move || {
            let (configuration, delegate, queue) = parts.into_inner();
            let machine = unsafe {
                VZVirtualMachine::initWithConfiguration_queue(
                    VZVirtualMachine::alloc(),
                    &configuration,
                    &queue,
                )
            };
            unsafe { machine.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
            let awake = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::UserInitiated,
                &NSString::from_str("a guest runs"),
            );
            let _ = sender.send(OnQueue(Objects {
                machine,
                _delegate: delegate,
                _awake: awake,
            }));
        });
        let objects = receiver.recv().map_err(|_| unanswered("create"))?;
        let machine = Machine {
            queue,
            objects: ManuallyDrop::new(Arc::new(objects)),
        };
        machine.complete("start", |vm, handler| unsafe {
            vm.startWithCompletionHandler(handler)
        })?;
        Ok(machine)
    }

    /// Asks the guest to power off; `stopped` reports `Stopped::Guest` when it has.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn request_stop(&self) -> Result<(), Error> {
        self.call(|vm, sender| {
            let result = unsafe { vm.requestStopWithError() };
            let _ = sender.send(result.map_err(|error| framework("request stop", &error)));
        })
        .recv()
        .unwrap_or_else(|_| Err(unanswered("request stop")))
    }

    /// Stands the machine still until [`Machine::resume`].
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn pause(&self) -> Result<(), Error> {
        self.complete("pause", |vm, handler| unsafe {
            vm.pauseWithCompletionHandler(handler)
        })
    }

    /// Lets a paused machine go on.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn resume(&self) -> Result<(), Error> {
        self.complete("resume", |vm, handler| unsafe {
            vm.resumeWithCompletionHandler(handler)
        })
    }

    /// Stops the machine at once, as pulling its power does.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn stop(&self) -> Result<(), Error> {
        self.complete("stop", |vm, handler| unsafe {
            vm.stopWithCompletionHandler(handler)
        })
    }

    /// Connects to a vsock port in the guest, waiting at most 5 s for the guest to answer.
    #[expect(
        unsafe_code,
        reason = "VZVirtualMachine device calls on its own queue; the completion handler's \
                  pointers are null or valid, and the connection's descriptor is open while \
                  the connection lives"
    )]
    pub fn connect(&self, port: u32) -> io::Result<Connection> {
        let refused = |message: String| io::Error::new(io::ErrorKind::ConnectionRefused, message);
        let queue = self.queue.clone();
        self.call(move |vm, sender| {
            let devices = unsafe { vm.socketDevices() };
            let Some(device) = devices
                .firstObject()
                .and_then(|device| device.downcast::<VZVirtioSocketDevice>().ok())
            else {
                let _ = sender.send(Err(refused("no vsock device".into())));
                return;
            };
            let handler = RcBlock::new(
                move |connection: *mut VZVirtioSocketConnection, error: *mut NSError| {
                    let result = match unsafe { (Retained::retain(connection), error.as_ref()) } {
                        (_, Some(error)) => Err(refused(message(error))),
                        (Some(connection), None) => Ok(Connection {
                            descriptor: unsafe { connection.fileDescriptor() },
                            object: ManuallyDrop::new(OnQueue(connection)),
                            queue: queue.clone(),
                        }),
                        (None, None) => Err(refused("no connection".into())),
                    };
                    let _ = sender.send(result);
                },
            );
            unsafe { device.connectToPort_completionHandler(port, &handler) };
        })
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "vsock connect")))
    }

    /// Runs `work` with the machine on its queue, without waiting.
    fn dispatch(&self, work: impl FnOnce(&VZVirtualMachine) + Send + 'static) {
        let objects = Arc::clone(&self.objects);
        self.queue.exec_async(move || work(&objects.0.machine));
    }

    /// Runs `work` with the machine on its queue; it, or a completion handler it passes on,
    /// sends the answer the returned receiver waits for.
    fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&VZVirtualMachine, Sender<T>) + Send + 'static,
    ) -> Receiver<T> {
        let (sender, receiver) = mpsc::channel();
        self.dispatch(move |vm| work(vm, sender));
        receiver
    }

    /// Calls `method` with a completion handler and waits for the handler.
    #[expect(
        unsafe_code,
        reason = "the completion handler's error is null or valid"
    )]
    fn complete(
        &self,
        operation: &'static str,
        method: impl FnOnce(&VZVirtualMachine, &DynBlock<dyn Fn(*mut NSError)>) + Send + 'static,
    ) -> Result<(), Error> {
        let answer = self.call(move |vm, sender| {
            let handler = RcBlock::new(move |error: *mut NSError| {
                let result = match unsafe { error.as_ref() } {
                    Some(error) => Err(framework(operation, error)),
                    None => Ok(()),
                };
                let _ = sender.send(result);
            });
            method(vm, &handler);
        });
        answer.recv().unwrap_or_else(|_| Err(unanswered(operation)))
    }
}

/// A connection to a vsock port in the guest. Virtualization.framework ends the connection when
/// its object is released, so the descriptor, and every duplicate of it, works only while this
/// value lives.
pub struct Connection {
    queue: DispatchRetained<DispatchQueue>,
    /// Released on `queue` when the connection is dropped.
    object: ManuallyDrop<OnQueue<Retained<VZVirtioSocketConnection>>>,
    descriptor: RawFd,
}

impl AsFd for Connection {
    #[expect(
        unsafe_code,
        reason = "the object owns the descriptor and lives as long as `self`"
    )]
    fn as_fd(&self) -> BorrowedFd<'_> {
        unsafe { BorrowedFd::borrow_raw(self.descriptor) }
    }
}

impl Connection {
    /// The descriptor as a file that is never closed: the framework's object owns it.
    #[expect(
        unsafe_code,
        reason = "the descriptor is open while `self` lives, and `ManuallyDrop` keeps the file \
                  from closing it"
    )]
    fn file(&self) -> ManuallyDrop<fs::File> {
        ManuallyDrop::new(unsafe { fs::File::from_raw_fd(self.descriptor) })
    }
}

impl io::Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.file().read(buffer)
    }
}

impl io::Write for Connection {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Connection {
    #[expect(unsafe_code, reason = "`object` is not used after this")]
    fn drop(&mut self) {
        let object = unsafe { ManuallyDrop::take(&mut self.object) };
        self.queue.exec_async(move || drop(object));
    }
}

impl Drop for Machine {
    #[expect(unsafe_code, reason = "`objects` is not used after this")]
    fn drop(&mut self) {
        let objects = unsafe { ManuallyDrop::take(&mut self.objects) };
        self.queue.exec_async(move || drop(objects));
    }
}

#[expect(
    unsafe_code,
    reason = "setters without preconditions beyond their types"
)]
fn configuration(
    hardware: &Hardware,
    files: &Files,
    serial: Serial,
    gpu: &Gpu,
) -> Result<Retained<VZVirtualMachineConfiguration>, Error> {
    let configuration = unsafe { VZVirtualMachineConfiguration::new() };
    unsafe {
        configuration.setCPUCount(hardware.cpus);
        configuration.setMemorySize(hardware.memory);

        let platform = VZGenericPlatformConfiguration::new();
        let identifier = identifier(&files.machine_identifier)?;
        platform.setMachineIdentifier(&identifier);
        platform.setNestedVirtualizationEnabled(hardware.nested_virtualization);
        configuration.setPlatform(&platform);

        let store_url = url(&files.efi_variables)?;
        let store = VZEFIVariableStore::initCreatingVariableStoreAtURL_options_error(
            VZEFIVariableStore::alloc(),
            &store_url,
            VZEFIVariableStoreInitializationOptions::AllowOverwrite,
        )
        .map_err(|error| framework("efi variable store", &error))?;
        let loader = VZEFIBootLoader::new();
        loader.setVariableStore(Some(&store));
        configuration.setBootLoader(Some(&loader));

        let block = VZVirtioBlockDeviceConfiguration::initWithAttachment(
            VZVirtioBlockDeviceConfiguration::alloc(),
            &disk(&files.disk)?.into_super(),
        );
        configuration.setStorageDevices(&NSArray::from_retained_slice(&[block.into_super()]));

        let address = hardware.mac;
        let mac = VZMACAddress::initWithString(
            VZMACAddress::alloc(),
            &NSString::from_str(&address.to_string()),
        )
        .ok_or_else(|| Error::Framework {
            operation: "network",
            message: format!("invalid MAC address `{address}`"),
        })?;
        let network = VZVirtioNetworkDeviceConfiguration::new();
        network.setAttachment(Some(&VZNATNetworkDeviceAttachment::new()));
        network.setMACAddress(&mac);
        configuration.setNetworkDevices(&NSArray::from_retained_slice(&[network.into_super()]));

        let console =
            VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                Some(&handle(serial.input)),
                Some(&handle(serial.output)),
            );
        let port = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        port.setAttachment(Some(&console));
        configuration.setSerialPorts(&NSArray::from_retained_slice(&[port.into_super()]));

        configuration.setEntropyDevices(&NSArray::from_retained_slice(&[
            VZVirtioEntropyDeviceConfiguration::new().into_super(),
        ]));
        custom::VZVirtualMachineConfigurationMacOS27::setCustomVirtioDevices(
            &*configuration,
            &NSArray::from_retained_slice(&[gpu.configuration()]),
        );
        configuration.setSocketDevices(&NSArray::from_retained_slice(&[
            VZVirtioSocketDeviceConfiguration::new().into_super(),
        ]));

        let mut streams = Vec::new();
        if hardware.sound.output {
            let output = VZVirtioSoundDeviceOutputStreamConfiguration::new();
            output.setSink(Some(&VZHostAudioOutputStreamSink::new()));
            streams.push(output.into_super());
        }
        if hardware.sound.input {
            let input = VZVirtioSoundDeviceInputStreamConfiguration::new();
            input.setSource(Some(&VZHostAudioInputStreamSource::new()));
            streams.push(input.into_super());
        }
        if !streams.is_empty() {
            let sound = VZVirtioSoundDeviceConfiguration::new();
            sound.setStreams(&NSArray::from_retained_slice(&streams));
            configuration.setAudioDevices(&NSArray::from_retained_slice(&[sound.into_super()]));
        }

        configuration
            .validateWithError()
            .map_err(|error| framework("validate", &error))?;
    }
    Ok(configuration)
}

/// The test build that this is, `<name>` of its bundle identifier `local.hypervisor.<name>`.
fn test_build() -> Option<String> {
    let identifier = NSBundle::mainBundle().bundleIdentifier()?.to_string();
    let name = identifier.strip_prefix("local.hypervisor.")?;
    Some(name.to_owned())
}

/// Whether this is the test build `scratch`. It takes nothing of the user's session: its windows open
/// without the focus, it takes no keys from macOS, and its guests' clipboard is a pasteboard of its own.
pub fn scratch() -> bool {
    test_build().is_some_and(|name| name == "scratch")
}

/// A test build's home, which holds its guests and the files that they put on the clipboard: `home`, beside
/// the app. `None` for the app itself.
pub fn test_home() -> Option<PathBuf> {
    test_build()?;
    let app = PathBuf::from(NSBundle::mainBundle().bundlePath().to_string());
    Some(app.with_file_name("home"))
}

/// A disk image, in the Mac's page cache; a flush of the guest's reaches the Mac's storage.
#[expect(unsafe_code, reason = "an initialiser without preconditions")]
fn disk(path: &Path) -> Result<Retained<VZDiskImageStorageDeviceAttachment>, Error> {
    let url = url(path)?;
    unsafe {
        VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
            VZDiskImageStorageDeviceAttachment::alloc(),
            &url,
            false,
            VZDiskImageCachingMode::Cached,
            VZDiskImageSynchronizationMode::Full,
        )
    }
    .map_err(|error| framework("disk", &error))
}

/// The machine identifier at `path`, which is made if it is missing.
#[expect(
    unsafe_code,
    reason = "VZGenericMachineIdentifier initialisers without preconditions"
)]
fn identifier(path: &Path) -> Result<Retained<VZGenericMachineIdentifier>, Error> {
    let file = |source| Error::File {
        path: path.to_owned(),
        source,
    };
    match fs::read(path) {
        Ok(bytes) => unsafe {
            VZGenericMachineIdentifier::initWithDataRepresentation(
                VZGenericMachineIdentifier::alloc(),
                &NSData::with_bytes(&bytes),
            )
        }
        .ok_or_else(|| {
            file(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a machine identifier",
            ))
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let identifier = unsafe { VZGenericMachineIdentifier::new() };
            fs::write(path, unsafe { identifier.dataRepresentation() }.to_vec()).map_err(file)?;
            Ok(identifier)
        }
        Err(error) => Err(file(error)),
    }
}

/// An NSFileHandle that owns `fd` and closes it when released.
fn handle(fd: OwnedFd) -> Retained<NSFileHandle> {
    NSFileHandle::initWithFileDescriptor_closeOnDealloc(
        NSFileHandle::alloc(),
        fd.into_raw_fd(),
        true,
    )
}

fn url(path: &Path) -> Result<Retained<NSURL>, Error> {
    NSURL::from_file_path(path).ok_or_else(|| not_a_path(path))
}

fn not_a_path(path: &Path) -> Error {
    Error::File {
        path: path.to_owned(),
        source: io::Error::new(io::ErrorKind::InvalidInput, "not a file path"),
    }
}

/// The error's `localizedDescription`, and its `localizedFailureReason` when present.
fn message(error: &NSError) -> String {
    let description = error.localizedDescription();
    match error.localizedFailureReason() {
        Some(reason) => format!("{description}: {reason}"),
        None => description.to_string(),
    }
}

fn framework(operation: &'static str, error: &NSError) -> Error {
    Error::Framework {
        operation,
        message: message(error),
    }
}

fn unanswered(operation: &'static str) -> Error {
    Error::Framework {
        operation,
        message: "the framework released the completion handler unanswered".into(),
    }
}
