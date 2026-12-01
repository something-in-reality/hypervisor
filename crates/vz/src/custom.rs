//! Virtualization.framework's custom virtio devices (macOS 27.0), which objc2-virtualization
//! 0.3.2 lacks, declared from the 27.0 SDK headers.
#![expect(
    unsafe_code,
    reason = "class, protocol and method declarations copied from the macOS 27.0 SDK headers"
)]
#![allow(
    non_snake_case,
    reason = "method names are the Objective-C selectors, as objc2 names them"
)]
#![allow(
    clippy::missing_safety_doc,
    reason = "`extern_protocol!` drops the protocols' `# Safety` docs"
)]

use std::ffi::c_void;

use block2::DynBlock;
use dispatch2::DispatchQueue;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{ClassType, extern_class, extern_conformance, extern_methods, extern_protocol};
use objc2_foundation::{NSArray, NSData, NSError, NSString, NSUInteger};
use objc2_virtualization::VZVirtualMachineConfiguration;

extern_class!(
    /// `VZCustomVirtioDeviceConfiguration`
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZCustomVirtioDeviceConfiguration;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZCustomVirtioDeviceConfiguration {}
);

impl VZCustomVirtioDeviceConfiguration {
    extern_methods!(
        #[unsafe(method(new))]
        pub fn new() -> Retained<Self>;

        #[unsafe(method(deviceID))]
        pub fn deviceID(&self) -> u16;

        #[unsafe(method(setDeviceID:))]
        pub fn setDeviceID(&self, device_id: u16);

        #[unsafe(method(PCIClassID))]
        pub fn PCIClassID(&self) -> u8;

        #[unsafe(method(setPCIClassID:))]
        pub fn setPCIClassID(&self, pci_class_id: u8);

        #[unsafe(method(PCISubclassID))]
        pub fn PCISubclassID(&self) -> u8;

        #[unsafe(method(setPCISubclassID:))]
        pub fn setPCISubclassID(&self, pci_subclass_id: u8);

        #[unsafe(method(virtioQueueCount))]
        pub fn virtioQueueCount(&self) -> u16;

        #[unsafe(method(setVirtioQueueCount:))]
        pub fn setVirtioQueueCount(&self, virtio_queue_count: u16);

        /// Features the guest must accept; `VIRTIO_F_VERSION_1` is always set.
        #[unsafe(method(mandatoryFeatures))]
        pub fn mandatoryFeatures(&self) -> Retained<VZVirtioFeatureSet>;

        #[unsafe(method(optionalFeatures))]
        pub fn optionalFeatures(&self) -> Retained<VZVirtioFeatureSet>;

        #[unsafe(method(deviceSpecificConfiguration))]
        pub fn deviceSpecificConfiguration(
            &self,
        ) -> Option<Retained<VZVirtioDeviceSpecificConfiguration>>;

        #[unsafe(method(setDeviceSpecificConfiguration:))]
        pub fn setDeviceSpecificConfiguration(
            &self,
            configuration: Option<&VZVirtioDeviceSpecificConfiguration>,
        );

        #[unsafe(method(provider))]
        pub fn provider(&self) -> Option<Retained<VZCustomVirtioDeviceProvider>>;

        #[unsafe(method(setProvider:))]
        pub fn setProvider(&self, provider: Option<&VZCustomVirtioDeviceProvider>);

        #[unsafe(method(maximumAllowedSharedMemoryRegionCount))]
        pub fn maximumAllowedSharedMemoryRegionCount() -> NSUInteger;

        #[unsafe(method(sharedMemoryRegions))]
        pub fn sharedMemoryRegions(
            &self,
        ) -> Retained<NSArray<VZVirtioSharedMemoryRegionConfiguration>>;

        #[unsafe(method(setSharedMemoryRegions:))]
        pub fn setSharedMemoryRegions(
            &self,
            regions: &NSArray<VZVirtioSharedMemoryRegionConfiguration>,
        );

        /// When `YES`, the device's delegate must implement the save and restore methods, or
        /// the framework raises an exception.
        #[unsafe(method(supportsSaveRestore))]
        pub fn supportsSaveRestore(&self) -> bool;

        #[unsafe(method(setSupportsSaveRestore:))]
        pub fn setSupportsSaveRestore(&self, supports_save_restore: bool);
    );
}

extern_class!(
    /// `VZCustomVirtioDevice`. The framework calls it and its delegate on `deviceQueue`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZCustomVirtioDevice;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZCustomVirtioDevice {}
);

impl VZCustomVirtioDevice {
    extern_methods!(
        #[unsafe(method(delegate))]
        pub fn delegate(
            &self,
        ) -> Option<Retained<ProtocolObject<dyn VZCustomVirtioDeviceDelegate>>>;

        /// A weak property.
        #[unsafe(method(setDelegate:))]
        pub fn setDelegate(
            &self,
            delegate: Option<&ProtocolObject<dyn VZCustomVirtioDeviceDelegate>>,
        );

        #[unsafe(method(deviceQueue))]
        pub fn deviceQueue(&self) -> Retained<DispatchQueue>;

        /// Valid after `customVirtioDeviceDidAcceptDriverOk:`.
        #[unsafe(method(negotiatedFeatures))]
        pub fn negotiatedFeatures(&self) -> Option<Retained<VZNegotiatedVirtioFeatureSet>>;

        #[unsafe(method(sharedMemoryRegions))]
        pub fn sharedMemoryRegions(&self) -> Retained<NSArray<VZVirtioSharedMemoryRegion>>;

        /// The guest RAM at `physical_address`, or `None` when the range is not guest RAM.
        #[unsafe(method(guestMemoryMappingAtPhysicalAddress:length:))]
        pub fn guestMemoryMappingAtPhysicalAddress_length(
            &self,
            physical_address: u64,
            length: usize,
        ) -> Option<Retained<VZGuestMemoryMapping>>;

        /// Valid after `customVirtioDeviceDidAcceptDriverOk:`.
        #[unsafe(method(queueAtIndex:))]
        pub fn queueAtIndex(&self, index: u16) -> Option<Retained<VZVirtioQueue>>;

        #[unsafe(method(requestDeviceReset))]
        pub fn requestDeviceReset(&self);

        /// The new configuration's data must have the size of the previous one, or the
        /// framework raises an exception.
        #[unsafe(method(updateDeviceSpecificConfiguration:completionHandler:))]
        pub unsafe fn updateDeviceSpecificConfiguration_completionHandler(
            &self,
            configuration: &VZVirtioDeviceSpecificConfiguration,
            completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
        );
    );
}

extern_protocol!(
    /// `VZCustomVirtioDeviceDelegate`: every method optional, called on the device's queue.
    ///
    /// # Safety
    /// Implementors' methods have the signatures the protocol declares.
    pub unsafe trait VZCustomVirtioDeviceDelegate: NSObjectProtocol {
        #[optional]
        #[unsafe(method(customVirtioDevice:didReceiveNotificationForQueue:))]
        unsafe fn customVirtioDevice_didReceiveNotificationForQueue(
            &self,
            device: &VZCustomVirtioDevice,
            queue: &VZVirtioQueue,
        );

        #[optional]
        #[unsafe(method(customVirtioDeviceDidAcceptDriverOk:))]
        unsafe fn customVirtioDeviceDidAcceptDriverOk(&self, device: &VZCustomVirtioDevice);

        #[optional]
        #[unsafe(method(customVirtioDeviceWillStop:))]
        unsafe fn customVirtioDeviceWillStop(&self, device: &VZCustomVirtioDevice);

        #[optional]
        #[unsafe(method(customVirtioDeviceWillPause:))]
        unsafe fn customVirtioDeviceWillPause(&self, device: &VZCustomVirtioDevice);

        #[optional]
        #[unsafe(method(customVirtioDeviceWillResume:))]
        unsafe fn customVirtioDeviceWillResume(&self, device: &VZCustomVirtioDevice);

        #[optional]
        #[unsafe(method(customVirtioDeviceWillReset:))]
        unsafe fn customVirtioDeviceWillReset(&self, device: &VZCustomVirtioDevice);

        /// The device's state; empty when it has none, `None` fails the save.
        #[optional]
        #[unsafe(method(customVirtioDeviceSaveStateForRestore:))]
        unsafe fn customVirtioDeviceSaveStateForRestore(
            &self,
            device: &VZCustomVirtioDevice,
        ) -> Option<Retained<NSData>>;

        /// `false` fails the restore.
        #[optional]
        #[unsafe(method(customVirtioDeviceShouldRestore:saveState:))]
        unsafe fn customVirtioDeviceShouldRestore_saveState(
            &self,
            device: &VZCustomVirtioDevice,
            save_state: &NSData,
        ) -> bool;
    }
);

extern_protocol!(
    /// `VZCustomVirtioDeviceConfigurationDelegate`.
    ///
    /// # Safety
    /// Implementors' methods have the signatures the protocol declares.
    pub unsafe trait VZCustomVirtioDeviceConfigurationDelegate: NSObjectProtocol {
        /// Called on the machine's queue when the machine is created.
        #[optional]
        #[unsafe(method(customVirtioConfiguration:didCreateDevice:))]
        unsafe fn customVirtioConfiguration_didCreateDevice(
            &self,
            configuration: &VZCustomVirtioDeviceConfiguration,
            device: &VZCustomVirtioDevice,
        );
    }
);

extern_class!(
    /// `VZCustomVirtioDeviceProvider`, the abstract base of the providers.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZCustomVirtioDeviceProvider;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZCustomVirtioDeviceProvider {}
);

extern_class!(
    /// `VZCustomVirtioDeviceDelegateProvider`: a device implemented in this process.
    #[unsafe(super(VZCustomVirtioDeviceProvider, NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZCustomVirtioDeviceDelegateProvider;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZCustomVirtioDeviceDelegateProvider {}
);

impl VZCustomVirtioDeviceDelegateProvider {
    extern_methods!(
        /// Holds `delegate` weakly. `device_queue` must be serial.
        #[unsafe(method(initWithDeviceQueue:delegate:))]
        pub fn initWithDeviceQueue_delegate(
            this: Allocated<Self>,
            device_queue: &DispatchQueue,
            delegate: &ProtocolObject<dyn VZCustomVirtioDeviceConfigurationDelegate>,
        ) -> Retained<Self>;

        #[unsafe(method(deviceQueue))]
        pub fn deviceQueue(&self) -> Retained<DispatchQueue>;

        #[unsafe(method(delegate))]
        pub fn delegate(
            &self,
        ) -> Option<Retained<ProtocolObject<dyn VZCustomVirtioDeviceConfigurationDelegate>>>;
    );
}

extern_class!(
    /// `VZGuestMemoryMapping`: guest RAM in the host's address space, valid until the machine
    /// reboots or stops.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZGuestMemoryMapping;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZGuestMemoryMapping {}
);

impl VZGuestMemoryMapping {
    extern_methods!(
        #[unsafe(method(mutableBytes))]
        pub fn mutableBytes(&self) -> *mut c_void;

        #[unsafe(method(physicalAddress))]
        pub fn physicalAddress(&self) -> u64;

        #[unsafe(method(length))]
        pub fn length(&self) -> NSUInteger;
    );
}

extern_class!(
    /// `VZVirtioFeatureSet`: feature bits 0 to 31 in `subset0`, 32 to 63 in `subset1`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioFeatureSet;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioFeatureSet {}
);

impl VZVirtioFeatureSet {
    extern_methods!(
        #[unsafe(method(subset0))]
        pub fn subset0(&self) -> u32;

        #[unsafe(method(setSubset0:))]
        pub fn setSubset0(&self, subset0: u32);

        #[unsafe(method(subset1))]
        pub fn subset1(&self) -> u32;

        #[unsafe(method(setSubset1:))]
        pub fn setSubset1(&self, subset1: u32);
    );
}

extern_class!(
    /// `VZNegotiatedVirtioFeatureSet`: feature bits 0 to 31 in `subset0`, 32 to 63 in
    /// `subset1`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZNegotiatedVirtioFeatureSet;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZNegotiatedVirtioFeatureSet {}
);

impl VZNegotiatedVirtioFeatureSet {
    extern_methods!(
        #[unsafe(method(subset0))]
        pub fn subset0(&self) -> u32;

        #[unsafe(method(subset1))]
        pub fn subset1(&self) -> u32;
    );
}

extern_class!(
    /// `VZVirtioDeviceSpecificConfiguration`: the device's configuration space.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioDeviceSpecificConfiguration;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioDeviceSpecificConfiguration {}
);

impl VZVirtioDeviceSpecificConfiguration {
    extern_methods!(
        #[unsafe(method(initWithConfigurationData:))]
        pub fn initWithConfigurationData(this: Allocated<Self>, data: &NSData) -> Retained<Self>;

        #[unsafe(method(configurationData))]
        pub fn configurationData(&self) -> Retained<NSData>;
    );
}

extern_class!(
    /// `VZVirtioQueue`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioQueue;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioQueue {}
);

impl VZVirtioQueue {
    extern_methods!(
        /// The next available element; notifications stay off until this returns `None`.
        #[unsafe(method(nextElement))]
        pub fn nextElement(&self) -> Option<Retained<VZVirtioQueueElement>>;

        #[unsafe(method(queueIndex))]
        pub fn queueIndex(&self) -> u16;

        #[unsafe(method(queueSize))]
        pub fn queueSize(&self) -> u16;
    );
}

extern_class!(
    /// `VZVirtioQueueElement`: one descriptor chain.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioQueueElement;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioQueueElement {}
);

impl VZVirtioQueueElement {
    extern_methods!(
        #[unsafe(method(readBuffersByteCount))]
        pub fn readBuffersByteCount(&self) -> NSUInteger;

        #[unsafe(method(readBuffersAvailableByteCount))]
        pub fn readBuffersAvailableByteCount(&self) -> NSUInteger;

        #[unsafe(method(writeBuffersByteCount))]
        pub fn writeBuffersByteCount(&self) -> NSUInteger;

        #[unsafe(method(writeBuffersAvailableByteCount))]
        pub fn writeBuffersAvailableByteCount(&self) -> NSUInteger;

        #[unsafe(method(writtenByteCount))]
        pub fn writtenByteCount(&self) -> NSUInteger;

        /// The remaining read buffers, referencing guest memory without a copy.
        #[unsafe(method(readBuffers))]
        pub fn readBuffers(&self) -> Retained<NSArray<NSData>>;

        #[unsafe(method(peekIntoReadBuffersWithExactLength:error:_))]
        pub fn peekIntoReadBuffersWithExactLength_error(
            &self,
            exact_length: NSUInteger,
        ) -> Result<Retained<NSData>, Retained<NSError>>;

        #[unsafe(method(readBytesWithExactLength:error:_))]
        pub fn readBytesWithExactLength_error(
            &self,
            exact_length: NSUInteger,
        ) -> Result<Retained<NSData>, Retained<NSError>>;

        /// # Safety
        /// `buffer` is writable for `exact_length` bytes.
        #[unsafe(method(readBytesIntoBuffer:exactLength:error:_))]
        pub unsafe fn readBytesIntoBuffer_exactLength_error(
            &self,
            buffer: *mut c_void,
            exact_length: NSUInteger,
        ) -> Result<(), Retained<NSError>>;

        #[unsafe(method(writeData:error:_))]
        pub fn writeData_error(&self, data: &NSData) -> Result<(), Retained<NSError>>;

        /// # Safety
        /// `buffer` is readable for `exact_length` bytes.
        #[unsafe(method(writeBuffer:exactLength:error:_))]
        pub unsafe fn writeBuffer_exactLength_error(
            &self,
            buffer: *mut c_void,
            exact_length: NSUInteger,
        ) -> Result<(), Retained<NSError>>;

        /// Returns the element to the guest; a second call raises an exception.
        #[unsafe(method(returnToQueue))]
        pub fn returnToQueue(&self);
    );
}

extern_class!(
    /// `VZVirtioSharedMemoryRegionConfiguration`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioSharedMemoryRegionConfiguration;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioSharedMemoryRegionConfiguration {}
);

impl VZVirtioSharedMemoryRegionConfiguration {
    extern_methods!(
        #[unsafe(method(initWithRegionID:size:))]
        pub fn initWithRegionID_size(
            this: Allocated<Self>,
            region_id: u8,
            size: u64,
        ) -> Retained<Self>;

        #[unsafe(method(regionID))]
        pub fn regionID(&self) -> u8;

        #[unsafe(method(size))]
        pub fn size(&self) -> u64;
    );
}

extern_class!(
    /// `VZVirtioSharedMemoryRegion`.
    #[unsafe(super(NSObject))]
    #[derive(Debug, PartialEq, Eq, Hash)]
    pub struct VZVirtioSharedMemoryRegion;
);

extern_conformance!(
    unsafe impl NSObjectProtocol for VZVirtioSharedMemoryRegion {}
);

impl VZVirtioSharedMemoryRegion {
    extern_methods!(
        #[unsafe(method(regionID))]
        pub fn regionID(&self) -> u8;

        #[unsafe(method(size))]
        pub fn size(&self) -> u64;

        /// # Safety
        /// `memory` is host memory of `size` bytes that stays mapped until unmapped; memory,
        /// offset and size are aligned to the host page size. The handler runs on the device's
        /// queue.
        #[unsafe(method(mapMemory:atOffset:size:completionHandler:))]
        pub unsafe fn mapMemory_atOffset_size_completionHandler(
            &self,
            memory: *mut c_void,
            offset: u64,
            size: u64,
            completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
        );

        /// # Safety
        /// Offset and size are aligned to the host page size. The handler runs on the device's
        /// queue.
        #[unsafe(method(unmapMemoryAtOffset:size:completionHandler:))]
        pub unsafe fn unmapMemoryAtOffset_size_completionHandler(
            &self,
            offset: u64,
            size: u64,
            completion_handler: &DynBlock<dyn Fn(*mut NSError)>,
        );
    );
}

/// `VZVirtualMachineConfiguration`'s macOS 27.0 properties.
///
/// # Safety
/// Implemented only for `VZVirtualMachineConfiguration`.
pub unsafe trait VZVirtualMachineConfigurationMacOS27: ClassType + Sized {
    extern_methods!(
        #[unsafe(method(customVirtioDevices))]
        fn customVirtioDevices(&self) -> Retained<NSArray<VZCustomVirtioDeviceConfiguration>>;

        #[unsafe(method(setCustomVirtioDevices:))]
        fn setCustomVirtioDevices(&self, devices: &NSArray<VZCustomVirtioDeviceConfiguration>);

        #[unsafe(method(label))]
        fn label(&self) -> Option<Retained<NSString>>;

        /// Non-empty, at most 64 characters, at least one not whitespace.
        #[unsafe(method(setLabel:))]
        fn setLabel(&self, label: Option<&NSString>);
    );
}

unsafe impl VZVirtualMachineConfigurationMacOS27 for VZVirtualMachineConfiguration {}
