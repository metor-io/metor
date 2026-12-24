//! Plot frames gpui samples in place (the browser).
//!
//! gpui's windows and the plots draw on one device there, so a plot resolves
//! into a texture and gpui samples it with `paint_texture`. Plots are
//! submitted while the window paints, before gpui submits the window itself,
//! so a frame is ready for the very paint that recorded it.
//!
//! gpui may draw the last window again at any time, so the texture it shows
//! must hold still while the next frame renders and each target keeps a small
//! pool. A texture is free again once the pool holds its only reference: the
//! plot's current frame and gpui's scenes each hold one until they are done
//! with it.

use std::rc::Rc;

use super::gpu::TARGET_FORMAT;

/// Most textures one plot cycles through: the plot's current frame, the
/// window on screen, the window being built, and one to render into. A frame
/// finding none free is skipped.
const POOL_SIZE: usize = 4;

pub(super) struct TexturePool {
    pub(super) width: u32,
    pub(super) height: u32,
    textures: Vec<Rc<wgpu::TextureView>>,
}

impl TexturePool {
    pub(super) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            textures: Vec::new(),
        }
    }

    /// A texture nothing else holds, to resolve into.
    pub(super) fn acquire(&mut self, device: &wgpu::Device) -> Option<Rc<wgpu::TextureView>> {
        if let Some(free) = self.textures.iter().find(|t| Rc::strong_count(t) == 1) {
            return Some(free.clone());
        }
        if self.textures.len() == POOL_SIZE {
            return None;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("plot frame"),
            size: wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = Rc::new(texture.create_view(&wgpu::TextureViewDescriptor::default()));
        self.textures.push(view.clone());
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_texture_still_shown_is_never_handed_out() {
        let Some(ctx) = crate::gpu_context::GpuContext::get() else {
            eprintln!("no GPU adapter; skipping");
            return;
        };
        let mut pool = TexturePool::new(8, 8);
        let mut shown: Vec<_> = (0..POOL_SIZE)
            .map(|_| pool.acquire(&ctx.device).unwrap())
            .collect();
        for (i, a) in shown.iter().enumerate() {
            assert!(shown[..i].iter().all(|b| !Rc::ptr_eq(a, b)));
        }
        assert!(pool.acquire(&ctx.device).is_none());

        let done = Rc::as_ptr(&shown.remove(1));
        assert_eq!(Rc::as_ptr(&pool.acquire(&ctx.device).unwrap()), done);
    }
}
