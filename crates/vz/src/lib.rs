//! A guest as Virtualization.framework runs it, and the Mac's pasteboard. The crate is empty off
//! macOS.
#![cfg(target_os = "macos")]

pub mod custom;
#[cfg(feature = "gpu")]
mod display;
#[cfg(feature = "gpu")]
mod gpu;
pub mod pasteboard;
#[cfg(feature = "gpu")]
mod qos;

#[cfg(feature = "gpu")]
pub use display::Screens;
/// Without the `gpu` feature there are no display windows.
#[cfg(not(feature = "gpu"))]
#[derive(Clone)]
pub enum Screens {}

#[cfg(not(feature = "gpu"))]
impl Screens {
    pub fn on_input(&self, _: impl Fn(&[hypervisor_core::protocol::InputEvent]) + Send + 'static) {
        match *self {}
    }
}

use std::fs;
use std::io;
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use hypervisor_core::config::{Hardware, Host, ROSETTA_TAG, Renderer};
use hypervisor_core::protocol::{Battery, BatteryStatus, Power};
use objc2::rc::Retained;
use objc2::runtime::{Bool, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFBoolean, CFNumber, CFString, CFType};
use objc2_foundation::{
    NSActivityOptions, NSArray, NSData, NSError, NSFileHandle, NSObject, NSObjectProtocol,
    NSProcessInfo, NSString, NSURL,
};
use objc2_io_kit::{
    IOPSCopyPowerSourcesInfo, IOPSCopyPowerSourcesList, IOPSGetPowerSourceDescription,
    IOPSGetProvidingPowerSourceType,
};
use objc2_virtualization::*;

mod notify;
pub use notify::notify;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A Virtualization.framework error, with the operation that raised it.
    #[error("{operation}: {message}")]
    Framework {
        operation: &'static str,
        message: String,
    },
    /// Virtualization.framework had not answered the operation by its deadline; the operation
    /// may still be running.
    #[error("{operation}: not finished in time")]
    TimedOut { operation: &'static str },
    /// An operation on the file at `path` failed.
    #[error("`{path}`")]
    File {
        path: std::path::PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The Mac's limits: `NSProcessInfo`'s processor count and physical memory,
/// `VZVirtualMachineConfiguration.maximumAllowedMemorySize`, and whether nested virtualization is
/// supported and Rosetta installed.
#[expect(unsafe_code, reason = "class properties without preconditions")]
pub fn host() -> Host {
    let process = NSProcessInfo::processInfo();
    Host {
        cpus: process.processorCount(),
        memory: process.physicalMemory(),
        maximum_guest_memory: unsafe { VZVirtualMachineConfiguration::maximumAllowedMemorySize() },
        nested_virtualization: unsafe {
            VZGenericPlatformConfiguration::isNestedVirtualizationSupported()
        },
        rosetta: unsafe { VZLinuxRosettaDirectoryShare::availability() }
            == VZLinuxRosettaAvailability::Installed,
    }
}

/// Asks macOS for the microphone when it has not decided yet, and returns at once. The prompt then
/// comes now: at the guest's first capture, Virtualization.framework holds the stream's start
/// until the prompt is answered, and the guest's sound device stops answering.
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

/// The Mac's power source and internal battery, from IOKit's power sources.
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
            let capacity = number("Current Capacity")? * 100 / number("Max Capacity")?.max(1);
            let status = match (flag("Is Charging"), ac, flag("Is Charged")) {
                (true, _, _) => BatteryStatus::Charging,
                (false, false, _) => BatteryStatus::Discharging,
                (false, true, true) => BatteryStatus::Full,
                (false, true, false) => BatteryStatus::NotCharging,
            };
            Some(Battery {
                capacity: capacity.clamp(0, 100) as u8,
                status,
            })
        });
    Power { ac, battery }
}

/// The guest's serial console: the descriptor the guest reads and the one it writes.
pub struct Serial {
    pub input: OwnedFd,
    pub output: OwnedFd,
}

/// How a machine starts.
pub enum Start<'a> {
    /// A cold boot from the disk, with the EFI variable store created anew.
    Boot,
    /// From the machine state saved at this path, with the EFI variable store as it is.
    Restore(&'a Path),
}

/// Why a machine stopped by itself.
#[derive(Debug)]
pub enum Stopped {
    /// The guest powered off.
    Guest,
    /// The machine failed.
    Error(String),
}

/// A started machine. Every method blocks until Virtualization.framework has answered.
pub struct Machine {
    queue: DispatchRetained<DispatchQueue>,
    /// Released on `queue` when the machine is dropped.
    objects: ManuallyDrop<Arc<OnQueue<Objects>>>,
    /// Why the configuration's state cannot be saved, if it cannot.
    unsaveable: Option<String>,
}

/// The machine and its delegate, which the machine holds weakly.
struct Objects {
    machine: Retained<VZVirtualMachine>,
    _delegate: Retained<Delegate>,
    /// Keeps the Mac from idle sleep while the machine exists (`pmset -g assertions` lists
    /// `PreventUserIdleSystemSleep`).
    _awake: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    /// The GPU device, which its configuration's provider holds weakly.
    _gpu: Option<Retained<NSObject>>,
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
        #[ivars = Box<dyn Fn(Stopped) + Send>]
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
        pub(super) fn new(stopped: Box<dyn Fn(Stopped) + Send>) -> Retained<Self> {
            unsafe { msg_send![super(Self::alloc().set_ivars(stopped)), init] }
        }
    }
}
use delegate::Delegate;

impl Machine {
    /// Builds the machine `hardware` describes (`configuration`) and starts it as `start` says.
    ///
    /// The machine identifier is read from `machine_identifier`, created when missing.
    /// `stopped` is called once, on the machine's queue, if the machine stops by itself. With an
    /// input stream, macOS is asked for the microphone now (`request_microphone`).
    ///
    /// # Errors
    ///
    /// A configuration the framework refuses, a file it cannot use, or a start or restore that
    /// fails; nothing keeps running then.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn start(
        hardware: &Hardware,
        efi_variables: &Path,
        machine_identifier: &Path,
        serial: Serial,
        start: Start<'_>,
        screens: Option<Screens>,
        stopped: impl Fn(Stopped) + Send + 'static,
    ) -> Result<Machine, Error> {
        let boot = matches!(start, Start::Boot);
        if hardware.sound.input {
            request_microphone();
        }
        let gpu = gpu(screens, hardware.renderer)?;
        let custom: Vec<_> = gpu.iter().map(|(_, c)| c.clone()).collect();
        let configuration = configuration(
            hardware,
            efi_variables,
            machine_identifier,
            serial,
            boot,
            &custom,
        )?;
        let gpu = gpu.map(|(device, _)| device);
        let unsaveable = unsafe { configuration.validateSaveRestoreSupportWithError() }
            .err()
            .map(|error| message(&error));
        let delegate = Delegate::new(Box::new(stopped));
        let queue = DispatchQueue::new("hypervisor.machine", DispatchQueueAttr::SERIAL);
        let (sender, receiver) = mpsc::channel();
        let parts = OnQueue((configuration, delegate, gpu, queue.clone()));
        queue.exec_async(move || {
            let (configuration, delegate, gpu, queue) = parts.into_inner();
            let machine = unsafe {
                VZVirtualMachine::initWithConfiguration_queue(
                    VZVirtualMachine::alloc(),
                    &configuration,
                    &queue,
                )
            };
            unsafe { machine.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
            let awake = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                NSActivityOptions::IdleSystemSleepDisabled,
                &NSString::from_str("a guest runs"),
            );
            let _ = sender.send(OnQueue(Objects {
                machine,
                _delegate: delegate,
                _awake: awake,
                _gpu: gpu,
            }));
        });
        let objects = receiver.recv().map_err(|_| unanswered("create"))?;
        let machine = Machine {
            queue,
            objects: ManuallyDrop::new(Arc::new(objects)),
            unsaveable,
        };
        match start {
            Start::Boot => machine.complete("start", |vm, handler| unsafe {
                vm.startWithCompletionHandler(handler)
            })?,
            Start::Restore(path) => {
                let url = url(path)?;
                machine.complete("restore", move |vm, handler| unsafe {
                    vm.restoreMachineStateFromURL_completionHandler(&url, handler)
                })?;
                machine.complete("resume", |vm, handler| unsafe {
                    vm.resumeWithCompletionHandler(handler)
                })?;
            }
        }
        Ok(machine)
    }

    /// Pauses the machine and saves its state to `state`, waiting at most `limit` for both. The
    /// machine stays paused.
    ///
    /// # Errors
    ///
    /// A configuration that cannot be saved (a custom device without save support) is refused
    /// before the machine is paused. When saving fails, the machine is resumed. When `limit`
    /// passes first, `Error::TimedOut`: the framework is still pausing or saving, the machine is
    /// left to it, and the file at `state` is incomplete.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn save(&self, state: &Path, limit: Duration) -> Result<(), Error> {
        if let Some(message) = &self.unsaveable {
            return Err(Error::Framework {
                operation: "save",
                message: message.clone(),
            });
        }
        let url = url(state)?;
        let deadline = Some(Instant::now() + limit);
        self.complete_by("pause", deadline, |vm, handler| unsafe {
            vm.pauseWithCompletionHandler(handler)
        })?;
        self.complete_by("save", deadline, move |vm, handler| unsafe {
            vm.saveMachineStateToURL_completionHandler(&url, handler)
        })
        .inspect_err(|error| {
            // A save that failed leaves a paused machine to resume; one still running does not.
            if !matches!(error, Error::TimedOut { .. }) {
                let _ = self.complete("resume", |vm, handler| unsafe {
                    vm.resumeWithCompletionHandler(handler)
                });
            }
        })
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

    /// Stops the machine at once, as pulling its power does.
    #[expect(unsafe_code, reason = "VZVirtualMachine calls on its own queue")]
    pub fn stop(&self) -> Result<(), Error> {
        self.complete("stop", |vm, handler| unsafe {
            vm.stopWithCompletionHandler(handler)
        })
    }

    /// Sets the balloon's target: the memory the guest has, in bytes.
    #[expect(unsafe_code, reason = "VZVirtualMachine device calls on its own queue")]
    pub fn set_memory(&self, bytes: u64) {
        self.dispatch(move |vm| {
            let devices = unsafe { vm.memoryBalloonDevices() };
            let balloon = devices.firstObject().and_then(|device| {
                device
                    .downcast::<VZVirtioTraditionalMemoryBalloonDevice>()
                    .ok()
            });
            if let Some(balloon) = balloon {
                unsafe { balloon.setTargetVirtualMachineMemorySize(bytes) };
            }
        });
    }

    /// Attaches the disk image at `image` to the USB controller as a mass storage device.
    #[expect(
        unsafe_code,
        reason = "configuration objects built before use; VZUSBController calls on the machine's queue"
    )]
    pub fn attach(&self, image: &Path, read_only: bool) -> Result<UsbDisk, Error> {
        let attachment = disk(image, read_only)?;
        let device = unsafe {
            let configuration = VZUSBMassStorageDeviceConfiguration::initWithAttachment(
                VZUSBMassStorageDeviceConfiguration::alloc(),
                &attachment,
            );
            VZUSBMassStorageDevice::initWithConfiguration(
                VZUSBMassStorageDevice::alloc(),
                &configuration,
            )
        };
        let attached = OnQueue(device.clone());
        self.complete("attach usb disk", move |vm, handler| {
            let device = attached.into_inner();
            if let Some(controller) = unsafe { vm.usbControllers() }.firstObject() {
                unsafe {
                    controller
                        .attachDevice_completionHandler(ProtocolObject::from_ref(&*device), handler)
                }
            }
        })?;
        Ok(UsbDisk {
            device: ManuallyDrop::new(OnQueue(device)),
            queue: self.queue.clone(),
        })
    }

    /// Detaches a disk `attach` attached.
    #[expect(unsafe_code, reason = "VZUSBController calls on the machine's queue")]
    pub fn detach(&self, disk: UsbDisk) -> Result<(), Error> {
        let device = OnQueue(disk.device.0.clone());
        self.complete("detach usb disk", move |vm, handler| {
            let device = device.into_inner();
            if let Some(controller) = unsafe { vm.usbControllers() }.firstObject() {
                unsafe {
                    controller
                        .detachDevice_completionHandler(ProtocolObject::from_ref(&*device), handler)
                }
            }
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
    fn complete(
        &self,
        operation: &'static str,
        method: impl FnOnce(&VZVirtualMachine, &DynBlock<dyn Fn(*mut NSError)>) + Send + 'static,
    ) -> Result<(), Error> {
        self.complete_by(operation, None, method)
    }

    /// Calls `method` with a completion handler and waits for the handler, until `deadline` when
    /// there is one: then `Error::TimedOut`, and the handler's answer is dropped when it comes.
    #[expect(
        unsafe_code,
        reason = "the completion handler's error is null or valid"
    )]
    fn complete_by(
        &self,
        operation: &'static str,
        deadline: Option<Instant>,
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
        let Some(deadline) = deadline else {
            return answer.recv().unwrap_or_else(|_| Err(unanswered(operation)));
        };
        match answer.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(Error::TimedOut { operation }),
            Err(RecvTimeoutError::Disconnected) => Err(unanswered(operation)),
        }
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

/// A disk image attached as a USB mass storage device. Dropping it leaves it attached.
pub struct UsbDisk {
    queue: DispatchRetained<DispatchQueue>,
    /// Released on `queue` when dropped.
    device: ManuallyDrop<OnQueue<Retained<VZUSBMassStorageDevice>>>,
}

impl Drop for UsbDisk {
    #[expect(unsafe_code, reason = "`device` is not used after this")]
    fn drop(&mut self) {
        let device = unsafe { ManuallyDrop::take(&mut self.device) };
        self.queue.exec_async(move || drop(device));
    }
}

impl Drop for Machine {
    #[expect(unsafe_code, reason = "`objects` is not used after this")]
    fn drop(&mut self) {
        let objects = unsafe { ManuallyDrop::take(&mut self.objects) };
        self.queue.exec_async(move || drop(objects));
    }
}

/// The machine's configuration, validated: the EFI boot loader, virtio-blk on the disk, a USB
/// controller for `Machine::attach`, NAT under the derived MAC, the serial console, entropy, the
/// memory balloon, the custom devices, vsock, one virtio-fs device per share and one for
/// Rosetta, and the sound streams. A cold `boot` creates the EFI variable store anew.
#[expect(
    unsafe_code,
    reason = "configuration objects built on one thread before any machine uses them; the \
              framework's setters have no preconditions beyond their types"
)]
fn configuration(
    hardware: &Hardware,
    efi_variables: &Path,
    machine_identifier: &Path,
    serial: Serial,
    boot: bool,
    custom: &[Retained<custom::VZCustomVirtioDeviceConfiguration>],
) -> Result<Retained<VZVirtualMachineConfiguration>, Error> {
    let configuration = unsafe { VZVirtualMachineConfiguration::new() };
    unsafe {
        configuration.setCPUCount(hardware.cpus);
        configuration.setMemorySize(hardware.memory);

        let platform = VZGenericPlatformConfiguration::new();
        let identifier = identifier(machine_identifier)?;
        platform.setMachineIdentifier(&identifier);
        platform.setNestedVirtualizationEnabled(hardware.nested_virtualization);
        configuration.setPlatform(&platform);

        let store_url = url(efi_variables)?;
        let store = if boot {
            VZEFIVariableStore::initCreatingVariableStoreAtURL_options_error(
                VZEFIVariableStore::alloc(),
                &store_url,
                VZEFIVariableStoreInitializationOptions::AllowOverwrite,
            )
            .map_err(|error| framework("efi variable store", &error))?
        } else {
            VZEFIVariableStore::initWithURL(VZEFIVariableStore::alloc(), &store_url)
        };
        let loader = VZEFIBootLoader::new();
        loader.setVariableStore(Some(&store));
        configuration.setBootLoader(Some(&loader));

        let block = VZVirtioBlockDeviceConfiguration::initWithAttachment(
            VZVirtioBlockDeviceConfiguration::alloc(),
            &disk(&hardware.disk, false)?.into_super(),
        );
        configuration.setStorageDevices(&NSArray::from_retained_slice(&[block.into_super()]));
        configuration.setUsbControllers(&NSArray::from_retained_slice(&[
            VZXHCIControllerConfiguration::new().into_super(),
        ]));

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
        configuration.setMemoryBalloonDevices(&NSArray::from_retained_slice(&[
            VZVirtioTraditionalMemoryBalloonDeviceConfiguration::new().into_super(),
        ]));
        if !custom.is_empty() {
            custom::VZVirtualMachineConfigurationMacOS27::setCustomVirtioDevices(
                &*configuration,
                &NSArray::from_retained_slice(custom),
            );
        }
        configuration.setSocketDevices(&NSArray::from_retained_slice(&[
            VZVirtioSocketDeviceConfiguration::new().into_super(),
        ]));

        let mut shares = hardware
            .shares
            .iter()
            .map(|share| {
                let path = directory_url(&share.path)?;
                let directory = VZSharedDirectory::initWithURL_readOnly(
                    VZSharedDirectory::alloc(),
                    &path,
                    share.read_only,
                );
                let single = VZSingleDirectoryShare::initWithDirectory(
                    VZSingleDirectoryShare::alloc(),
                    &directory,
                );
                let device = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                    VZVirtioFileSystemDeviceConfiguration::alloc(),
                    &NSString::from_str(&share.tag()),
                );
                device.setShare(Some(&single));
                Ok(device.into_super())
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if hardware.rosetta {
            let rosetta =
                VZLinuxRosettaDirectoryShare::initWithError(VZLinuxRosettaDirectoryShare::alloc())
                    .map_err(|error| framework("rosetta", &error))?;
            let device = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                VZVirtioFileSystemDeviceConfiguration::alloc(),
                &NSString::from_str(ROSETTA_TAG),
            );
            device.setShare(Some(&rosetta));
            shares.push(device.into_super());
        }
        configuration.setDirectorySharingDevices(&NSArray::from_retained_slice(&shares));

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

/// A custom device's implementation, and its configuration.
type CustomDevice = (
    Retained<NSObject>,
    Retained<custom::VZCustomVirtioDeviceConfiguration>,
);

/// The GPU device presenting into `screens`, and its configuration.
#[cfg(feature = "gpu")]
fn gpu(screens: Option<Screens>, renderer: Renderer) -> Result<Option<CustomDevice>, Error> {
    Ok(gpu::GpuDevice::new(screens, renderer)?.map(|device| {
        let configuration = device.configuration();
        (device.into_super(), configuration)
    }))
}

/// Without the `gpu` feature there is no GPU device.
#[cfg(not(feature = "gpu"))]
fn gpu(_: Option<Screens>, _: Renderer) -> Result<Option<CustomDevice>, Error> {
    Ok(None)
}

/// Runs `body` on a new thread while the main thread shows one window per display, and returns
/// what `body` returns.
#[cfg(feature = "gpu")]
pub fn display<T: Send + 'static>(
    title: &str,
    displays: u32,
    body: impl FnOnce(Screens) -> T + Send + 'static,
) -> Result<T, Error> {
    Ok(display::run(title, displays, body))
}

/// Without the `gpu` feature displays are refused.
#[cfg(not(feature = "gpu"))]
pub fn display<T: Send + 'static>(
    _: &str,
    _: u32,
    _: impl FnOnce(Screens) -> T + Send + 'static,
) -> Result<T, Error> {
    Err(Error::Framework {
        operation: "display",
        message: "this build has no displays; build with the `gpu` feature".into(),
    })
}

/// A disk image's attachment: caching `cached` (the Mac's page cache holds the image's data) and
/// synchronization `full` (a guest flush reaches the Mac's permanent storage).
#[expect(unsafe_code, reason = "an initialiser without preconditions")]
fn disk(
    path: &Path,
    read_only: bool,
) -> Result<Retained<VZDiskImageStorageDeviceAttachment>, Error> {
    let url = url(path)?;
    unsafe {
        VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_cachingMode_synchronizationMode_error(
            VZDiskImageStorageDeviceAttachment::alloc(),
            &url,
            read_only,
            VZDiskImageCachingMode::Cached,
            VZDiskImageSynchronizationMode::Full,
        )
    }
    .map_err(|error| framework("disk", &error))
}

/// The machine identifier stored at `path`, created and stored when the file is missing.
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

fn directory_url(path: &Path) -> Result<Retained<NSURL>, Error> {
    NSURL::from_directory_path(path).ok_or_else(|| not_a_path(path))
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
