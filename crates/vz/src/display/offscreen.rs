//! An offscreen display's textures: frames are copied into them as into a layer's drawables, at
//! the display's own refresh (`hypervisor_core::display::offscreen`), and no screen shows them.

use std::sync::Mutex;
use std::time::Duration;

use hypervisor_core::display::DRAWABLES;
use hypervisor_core::display::offscreen::Refreshes;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
};
use objc2_quartz_core::CACurrentMediaTime;

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

pub(super) struct Offscreen {
    device: Retained<ProtocolObject<dyn MTLDevice>>,
    refreshes: Mutex<Refreshes>,
    /// The textures for frames of the last size, and the one to fill next.
    textures: Mutex<(Vec<Texture>, usize)>,
}

impl Offscreen {
    /// Textures on `device` for a display refreshed `refresh` times a second.
    pub(super) fn new(device: Retained<ProtocolObject<dyn MTLDevice>>, refresh: u32) -> Self {
        Offscreen {
            device,
            refreshes: Mutex::new(Refreshes::new(refresh)),
            textures: Mutex::new((Vec::new(), 0)),
        }
    }

    /// Waits until the display can take another frame, and returns a texture of `width` by
    /// `height` pixels to copy it into; `None` when Metal has no memory for one.
    pub(super) fn next(&self, width: usize, height: usize) -> Option<Texture> {
        let wait = self.refreshes.lock().unwrap().ready() - CACurrentMediaTime();
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        let mut textures = self.textures.lock().unwrap();
        let (made, turn) = &mut *textures;
        if made
            .first()
            .is_none_or(|texture| (texture.width(), texture.height()) != (width, height))
        {
            *made = (0..DRAWABLES)
                .map(|_| self.texture(width, height))
                .collect::<Option<_>>()?;
        }
        *turn = (*turn + 1) % made.len();
        Some(made[*turn].clone())
    }

    /// The time on the media clock at which the display shows a frame whose copy ended at
    /// `copied`.
    pub(super) fn show(&self, copied: f64) -> f64 {
        self.refreshes.lock().unwrap().show(copied)
    }

    fn texture(&self, width: usize, height: usize) -> Option<Texture> {
        // A drawable's format, size and use: the destination of a blit, in the GPU's memory.
        let descriptor = unsafe {
            MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                MTLPixelFormat::BGRA8Unorm,
                width,
                height,
                false,
            )
        };
        descriptor.setStorageMode(MTLStorageMode::Private);
        descriptor.setUsage(MTLTextureUsage::ShaderRead);
        self.device.newTextureWithDescriptor(&descriptor)
    }
}
