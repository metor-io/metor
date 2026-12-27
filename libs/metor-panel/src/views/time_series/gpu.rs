//! GPU pipeline shared by every plot in the panel.
//!
//! A single process-wide [`PlotGpu`] global owns the wgpu pipelines and
//! shared storage buffers. Each caller holds a lightweight
//! [`PlotRenderState`] carrying its own off-screen target and the frame
//! currently blitted to its canvas.
//!
//! The pipeline operates on generic `(x, y)` data-space pairs — there is no
//! intrinsic notion of time. Time-series and XY-plot callers both build
//! `LineDraw`s whose `x`/`y` axes are [`AxisSource`]s; the time-series mode
//! sets `x = AxisSource::Timestamps` so the materializer reads timestamps
//! out of the same node carrying the Y-axis values.
//!
//! Frame lifecycle:
//! 1. Caller passes a `&[LineDraw]` to [`PlotRenderState::render`] from
//!    inside a canvas prepaint closure.
//! 2. `render` resizes or allocates the per-caller target, submits the
//!    draw, and returns a [`ReadbackHandle`]. `None` when a previous
//!    readback is still in flight or the scene is empty.
//! 3. The caller passes the handle to [`ReadbackHandle::spawn_and_set`],
//!    which reads the staging buffer on a background worker, builds a
//!    `RenderImage`, and installs it back via a field accessor.
//! 4. The paint closure blits `state.current_frame()` at
//!    [`PlotRenderState::placement`]: until the frame for the latest view
//!    lands, the last one moves with the view so a pan or zoom tracks the
//!    pointer instead of trailing it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bytemuck::{Pod, Zeroable};
use gpui::{Bounds, Context, Global, Hsla, Pixels, RenderImage, point, px, size};
use image::{Frame, ImageBuffer, Rgba};
use metor_db::time_series::TimeSeriesNodeSlice;
use metor_db::{Component, ComponentSchema};
use metor_proto::types::{PrimType, Timestamp};
use smallvec::SmallVec;

use super::bounds::PlotView;
use super::heatmap::{HeatmapPipeline, HeatmapState, IntensityDraw};
use super::{PlotBounds, PlotStyle};
use crate::gpu_context::GpuContext;
use metor_gpui::Theme;

const VALUE_CAPACITY: u32 = 1 << 22;
const VALUE_BUF_BYTES: u64 = VALUE_CAPACITY as u64 * 4;
pub(super) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
const SAMPLE_COUNT: u32 = 4;
const MICROS_PER_SEC: f64 = 1.0e6;
const UNIFORM_ALIGN: u64 = 256;
const MAX_TRACES: usize = 64;

/// Where one axis of a trace gets its values.
///
/// `Timestamps` reads from a node's `Timestamp` index; the materializer
/// scales microseconds to seconds so f32 storage retains precision over
/// long durations. `Element` reads one element of one component schema's
/// raw byte buffer at its native scale.
///
/// `LatestSampleIndex` and `LatestSampleElements` source from the *interior*
/// of one sample (the latest), iterating across element offsets within that
/// single sample rather than walking the time-series. Used by list plots to
/// render an FFT-style vector as index-vs-value.
#[derive(Clone, Copy)]
pub(crate) enum AxisSource<'a> {
    Timestamps,
    Element {
        component: &'a Component,
        element_index: usize,
    },
    LatestSampleIndex {
        len: usize,
    },
    LatestSampleElements {
        component: &'a Component,
        sample: &'a [u8],
        len: usize,
    },
    /// A derived min/max LoD component (`metor_db::lod`): each sample holds
    /// `[min_e0..min_eN, max_e0..max_eN]` f32 buckets. Renders as a zigzag
    /// through the line pipeline — two points per bucket, so every column
    /// spans its bucket's extremes, the same geometry min-max decimation
    /// produces from raw samples.
    MinMax {
        component: &'a Component,
        element_index: usize,
    },
}

impl<'a> AxisSource<'a> {
    /// Conversion factor applied during materialization so the GPU sees a
    /// numerically stable f32 even when the source range is huge (e.g.,
    /// microsecond timestamps).
    fn scale(&self) -> f64 {
        match self {
            AxisSource::Timestamps => 1.0 / MICROS_PER_SEC,
            AxisSource::Element { .. }
            | AxisSource::LatestSampleIndex { .. }
            | AxisSource::LatestSampleElements { .. }
            | AxisSource::MinMax { .. } => 1.0,
        }
    }
}

/// Draw inputs for one trace; callers build a slice of these per paint.
///
/// `y_min`/`y_max` are the data-space Y range of the trace's axis. The
/// materializer normalizes each Y sample into `[0,1]` against this range, so
/// the GPU's view uniform maps a fixed `0..1` regardless of axis — that's
/// what lets several axes with different scales share one render pass.
pub(crate) struct LineDraw<'a> {
    pub x: AxisSource<'a>,
    pub y: AxisSource<'a>,
    pub y_min: f64,
    pub y_max: f64,
    pub style: PlotStyle,
    pub color: Hsla,
    pub stroke_width: f32,
    /// Narrow the time-range cull below the view, in raw X units. Lets a
    /// trace render twice in one frame without overlap — min/max buckets
    /// for summarized history plus raw samples clipped to the live tail.
    pub x_clip: Option<(f64, f64)>,
    /// Acquisition-time window for paired XY samples, independent of numeric axes.
    pub time_clip: Option<(i64, i64)>,
}

/// Snap a decimation stride to the nearest power of 4.
///
/// Power-of-4 quantization keeps the sampled index set stable across small
/// zoom deltas (no "crawling" of rendered points), and scales the upload
/// unboundedly with data volume so extreme zoom-outs don't over-upload
/// the way a fixed LOD cap would.
fn quantize_stride(needed_stride: usize) -> usize {
    let n = needed_stride.max(1);
    let log2 = n.ilog2();
    let floor_p = 1usize << (log2 & !1);
    // `2 * floor_p` is the geometric midpoint between `floor_p` and `4 * floor_p`.
    if n >= floor_p * 2 {
        floor_p * 4
    } else {
        floor_p
    }
}

/// Per-frame bump allocator over the shared x/y storage buffers.
///
/// Cross-frame reuse is intentional dead weight here: decimation keeps each
/// trace's upload at ~`pixel_budget` samples regardless of source size, so
/// re-upload is cheap and we sidestep the aliasing problems a shared LRU
/// cache would have across traces.
struct ValueCache {
    /// Next free slot in samples (×4 bytes for the byte offset). Reset at
    /// the start of every `submit`.
    cursor: u32,
    /// Per-frame epoch for the X axis in raw plot-space units (microseconds
    /// for timestamps, native units for component elements).
    ///
    /// Anchored to the view's left edge each frame so `f32` precision is
    /// spent on the visible window rather than on the distance back to
    /// the oldest sample.
    epoch_x: f64,
    /// An upload this frame was clamped by buffer capacity; the rendered
    /// frame is missing samples and callers may want to surface that.
    truncated: bool,
}

impl ValueCache {
    fn new() -> Self {
        Self {
            cursor: 0,
            epoch_x: 0.0,
            truncated: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewUniform {
    scale: [f32; 2],
    offset: [f32; 2],
    viewport: [f32; 2],
    _pad: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LineUniform {
    color: [f32; 4],
    line_width: f32,
    _pad: [f32; 3],
}

/// Off-screen render target owned by one caller.
///
/// Wraps the MSAA color attachment, its resolve texture, and a
/// host-readable staging buffer, all sized to the caller's canvas.
struct RenderTarget {
    width: u32,
    height: u32,
    resolve_texture: wgpu::Texture,
    resolve_view: wgpu::TextureView,
    staging: wgpu::Buffer,
    padded_bytes_per_row: u32,
}

impl RenderTarget {
    fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let resolve_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("plot resolve"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let resolve_view = resolve_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let unpadded = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bytes_per_row = unpadded.div_ceil(align) * align;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("plot staging"),
            size: padded_bytes_per_row as u64 * height as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            width,
            height,
            resolve_texture,
            resolve_view,
            staging,
            padded_bytes_per_row,
        }
    }
}

/// Buffer writes recorded into the frame's command encoder through the
/// staging belt, so they land in order with the render passes around them:
/// every plot reuses the shared uniform and value buffers, and a copy
/// recorded after one plot's pass can't overwrite what that pass reads.
pub(super) struct Upload<'a> {
    belt: &'a mut wgpu::util::StagingBelt,
    encoder: &'a mut wgpu::CommandEncoder,
}

impl Upload<'_> {
    fn write(&mut self, target: &wgpu::Buffer, offset: u64, bytes: &[u8]) {
        let Some(size) = wgpu::BufferSize::new(bytes.len() as u64) else {
            return;
        };
        self.belt
            .write_buffer(self.encoder, target, offset, size)
            .copy_from_slice(bytes);
    }
}

/// Size of each staging-belt chunk: above a typical frame's per-trace
/// upload (a few thousand f32 pairs), so most writes share chunks.
const BELT_CHUNK: u64 = 1 << 20;

/// The multisampled color attachment every plot target draws into. It is
/// only ever resolved, never read back, so it is transient: memoryless on
/// Apple GPUs (the samples live in tile memory), which also keeps it out of
/// the driver's residency work on every submit.
fn msaa_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("plot msaa"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: SAMPLE_COUNT,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TRANSIENT_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

/// A target that resolves into a pool of IOSurfaces gpui composites
/// directly ([`super::surface`]), so frames never leave the GPU.
#[cfg(target_os = "macos")]
struct SurfaceTarget {
    width: u32,
    height: u32,
    pool: super::surface::SurfacePool,
}

/// One caller's target: resolved into IOSurfaces or textures where gpui can
/// composite them, else read back to the CPU.
enum Target {
    Readback(RenderTarget),
    #[cfg(target_os = "macos")]
    Surface(SurfaceTarget),
    #[cfg(target_family = "wasm")]
    Texture(super::texture_pool::TexturePool),
}

impl Target {
    fn new(ctx: &GpuContext, width: u32, height: u32) -> Self {
        let device = &ctx.device;
        #[cfg(target_family = "wasm")]
        if ctx.draws_windows {
            return Target::Texture(super::texture_pool::TexturePool::new(width, height));
        }
        #[cfg(target_os = "macos")]
        if surfaces_enabled()
            && let Some(pool) = super::surface::SurfacePool::new(device, width, height)
        {
            return Target::Surface(SurfaceTarget {
                width,
                height,
                pool,
            });
        }
        Target::Readback(RenderTarget::new(device, width, height))
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Target::Readback(t) => (t.width, t.height),
            #[cfg(target_os = "macos")]
            Target::Surface(t) => (t.width, t.height),
            #[cfg(target_family = "wasm")]
            Target::Texture(pool) => (pool.width, pool.height),
        }
    }
}

/// `METOR_PLOT_READBACK=1` forces the CPU readback path, to compare the two.
#[cfg(target_os = "macos")]
fn surfaces_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        let readback = std::env::var_os("METOR_PLOT_READBACK").is_some_and(|v| v != "0");
        tracing::info!(surfaces = !readback, "plot frame path");
        !readback
    })
}

/// A frame ready to paint.
#[derive(Clone)]
pub(crate) enum PlotFrame {
    /// Pixels read back to the CPU, uploaded to gpui's sprite atlas.
    Image(Arc<RenderImage>),
    /// An IOSurface gpui samples in place.
    #[cfg(target_os = "macos")]
    Surface(super::surface::SurfaceFrame),
    /// A texture on gpui's own device, sampled in place.
    #[cfg(target_family = "wasm")]
    Texture(std::rc::Rc<wgpu::TextureView>),
}

impl PlotFrame {
    /// Paint at `rect`, clipped to the canvas `bounds`.
    pub(crate) fn paint(
        &self,
        window: &mut gpui::Window,
        bounds: Bounds<Pixels>,
        rect: Bounds<Pixels>,
    ) {
        match self {
            PlotFrame::Image(img) => {
                let _ = window.paint_image(
                    bounds,
                    rect,
                    gpui::Corners::default(),
                    img.clone(),
                    0,
                    false,
                );
            }
            #[cfg(target_os = "macos")]
            PlotFrame::Surface(surface) => {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    window.paint_surface(rect, surface.0.clone());
                });
            }
            #[cfg(target_family = "wasm")]
            PlotFrame::Texture(texture) => {
                window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
                    window.paint_texture(rect, texture.clone());
                });
            }
        }
    }
}

/// What an in-flight frame resolves to once its GPU work completes.
enum Pending {
    Readback {
        staging: wgpu::Buffer,
        padded_bytes_per_row: u32,
    },
    #[cfg(target_os = "macos")]
    Surface(super::surface::SurfaceFrame),
    #[cfg(target_family = "wasm")]
    Texture(std::rc::Rc<wgpu::TextureView>),
}

/// Cookie representing an in-flight staging buffer readback.
///
/// Drive it to completion via [`ReadbackHandle::spawn_and_set`] on the
/// gpui side or [`ReadbackHandle::read_image`] directly on a worker.
pub(crate) struct ReadbackHandle {
    pending: Pending,
    width: u32,
    height: u32,
    in_flight: Arc<AtomicBool>,
    /// Whether this frame's uploads were clamped by buffer capacity.
    /// Travels with the frame so the degraded badge always describes the
    /// image actually on screen.
    truncated: bool,
    generation: u64,
    /// The view the frame was drawn at, so paint can move it to a newer one.
    view: PlotView,
}

impl ReadbackHandle {
    /// Block until GPU work finishes and hand back the frame: the surface
    /// it drew into, or the staging buffer's pixels wrapped into a
    /// `RenderImage`. Intended for background workers.
    #[cfg(test)]
    pub(crate) fn finish(self) -> Option<PlotFrame> {
        let ctx = GpuContext::get()?;
        let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
        self.complete()
    }

    /// [`Self::finish`] once the device has already been polled to idle.
    #[cfg(not(target_family = "wasm"))]
    fn complete(self) -> Option<PlotFrame> {
        self.complete_if(true)
    }

    /// Like [`Self::complete`], skipping buffer readback when `mapped_ok` is
    /// `false` (e.g. a failed WebGPU `map_async`) while still clearing
    /// `in_flight` so the view can recover on a later frame.
    fn complete_if(self, mapped_ok: bool) -> Option<PlotFrame> {
        let frame = match self.pending {
            Pending::Readback {
                staging,
                padded_bytes_per_row,
            } => {
                if !mapped_ok {
                    self.in_flight.store(false, Ordering::Release);
                    return None;
                }
                let bytes =
                    read_mapped_bytes(&staging, self.width, self.height, padded_bytes_per_row);
                staging.unmap();
                bytes
                    .and_then(|bytes| {
                        ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(self.width, self.height, bytes)
                    })
                    .map(|buffer| {
                        let frames = SmallVec::from_elem(Frame::new(buffer), 1);
                        PlotFrame::Image(Arc::new(RenderImage::new(frames)))
                    })
            }
            #[cfg(target_os = "macos")]
            Pending::Surface(surface) => Some(PlotFrame::Surface(surface)),
            #[cfg(target_family = "wasm")]
            Pending::Texture(texture) => Some(PlotFrame::Texture(texture)),
        };
        self.in_flight.store(false, Ordering::Release);
        frame
    }

    /// Run the readback on the background executor and install the
    /// resulting frame via `access(t).set_frame()`.
    ///
    /// `access` lets this helper reach whichever field the caller stores
    /// its [`PlotRenderState`] in, replacing a block of task/update/notify
    /// boilerplate at every call site.
    ///
    /// The wait starts at the next [`PlotGpu::flush`], which submits the
    /// frame this handle's work was recorded into.
    pub(crate) fn spawn_and_set<T: 'static>(
        self,
        cx: &mut Context<T>,
        access: fn(&mut T) -> &mut PlotRenderState,
    ) {
        let entity = cx.weak_entity();
        let (truncated, generation, view) = (self.truncated, self.generation, self.view.clone());
        let install = move |frame: Option<PlotFrame>, cx: &mut gpui::App| {
            let _ = entity.update(cx, |t, cx| {
                let state = access(t);
                match frame {
                    Some(frame) if state.generation == generation => {
                        state.set_frame(frame, view, truncated)
                    }
                    Some(_) => {}
                    // Nothing to show for that render: let the next request redo it.
                    None => state.drawn = None,
                }
                cx.notify();
            });
        };
        PlotGpu::with(cx, |gpu| {
            gpu.pending_waits.push(PendingFrame {
                handle: self,
                install: Box::new(install),
            })
        });
    }
}

/// Global owning the wgpu pipelines and shared storage buffers.
///
/// Stored as a [`gpui::Global`] and lazy-initialized on the first
/// [`PlotRenderState::render`] call.
pub(super) struct PlotGpu {
    ctx: Arc<GpuContext>,
    line_pipeline: wgpu::RenderPipeline,
    scatter_pipeline: wgpu::RenderPipeline,
    bars_pipeline: wgpu::RenderPipeline,
    heatmap: HeatmapPipeline,
    view_buf: wgpu::Buffer,
    view_bg: wgpu::BindGroup,
    line_buf: wgpu::Buffer,
    line_bg: wgpu::BindGroup,
    x_buf: wgpu::Buffer,
    y_buf: wgpu::Buffer,
    storage_bg: wgpu::BindGroup,
    cache: ValueCache,
    upload_x: Vec<f32>,
    upload_y: Vec<f32>,
    select_scratch: Vec<u32>,
    /// Every upload goes through here into `frame`, never `queue.write_buffer`
    /// (which allocates a fresh staging buffer per call).
    belt: wgpu::util::StagingBelt,
    /// One encoder collects every plot drawn this frame, so the whole frame
    /// costs one command buffer, not one per plot; [`Self::flush`] submits it.
    frame: Option<wgpu::CommandEncoder>,
    /// Readback staging buffers to map once `frame` is submitted: mapping a
    /// buffer an unsubmitted encoder still writes would fail validation.
    pending_maps: Vec<wgpu::Buffer>,
    /// Completion waits to start once `frame` is submitted; one started
    /// earlier would wait on GPU work that hasn't been sent yet.
    pending_waits: Vec<PendingFrame>,
    /// One MSAA attachment per target size, shared by every plot of that
    /// size: plots draw one after another, so they never need two at once.
    msaa: std::collections::HashMap<(u32, u32), wgpu::TextureView>,
}

/// A recorded plot frame waiting for its GPU work, and how to install it.
struct PendingFrame {
    handle: ReadbackHandle,
    install: Box<dyn FnOnce(Option<PlotFrame>, &mut gpui::App)>,
}

/// Sizes the MSAA cache holds before it starts over (each is memoryless, so
/// this only bounds the bookkeeping while a window is being resized).
const MSAA_SIZES: usize = 32;

/// The shared renderer, built for the first plot drawn.
///
/// Set once, then changed only through the cell: a gpui global changed
/// through `update_global` counts as changed for every cached view that read
/// it, and the renderer changes with every plot drawn. Not a thread-local
/// either: its wgpu resources must drop with the app, before wgpu's own
/// thread-locals are torn down.
#[derive(Default)]
struct PlotGpuCell(std::cell::RefCell<Option<PlotGpu>>);

impl Global for PlotGpuCell {}

impl PlotGpu {
    /// Run `f` on the renderer, if one was built.
    fn with<R>(cx: &gpui::App, f: impl FnOnce(&mut PlotGpu) -> R) -> Option<R> {
        let cell = cx.try_global::<PlotGpuCell>()?;
        cell.0.borrow_mut().as_mut().map(f)
    }

    /// Run `f` on the renderer, building it first if need be. `None` when
    /// there's no GPU to build it on.
    fn with_or_init<R>(cx: &mut gpui::App, f: impl FnOnce(&mut PlotGpu) -> R) -> Option<R> {
        if !cx.has_global::<PlotGpuCell>() {
            cx.set_global(PlotGpuCell::default());
        }
        let cell = cx.global::<PlotGpuCell>();
        let mut gpu = cell.0.borrow_mut();
        if gpu.is_none() {
            *gpu = GpuContext::for_plots(cx).map(PlotGpu::new);
        }
        gpu.as_mut().map(f)
    }

    fn new(ctx: Arc<GpuContext>) -> Self {
        let device = &ctx.device;

        let line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("line.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("line.wgsl").into()),
        });
        let scatter_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scatter.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scatter.wgsl").into()),
        });
        let bars_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bars.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("bars.wgsl").into()),
        });

        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("view"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let line_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("line uniform"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let storage_entry = |b| wgpu::BindGroupLayoutEntry {
            binding: b,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let storage_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("line storage"),
            entries: &[storage_entry(0), storage_entry(1)],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("line pipeline"),
            bind_group_layouts: &[
                Some(&view_layout),
                Some(&line_layout),
                Some(&storage_layout),
            ],
            immediate_size: 0,
        });

        let make_pipeline = |label: &str, shader: &wgpu::ShaderModule| -> wgpu::RenderPipeline {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vertex"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState {
                    count: SAMPLE_COUNT,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fragment"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET_FORMAT,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };

        let line_pipeline = make_pipeline("line pipeline", &line_shader);
        let scatter_pipeline = make_pipeline("scatter pipeline", &scatter_shader);
        let bars_pipeline = make_pipeline("bars pipeline", &bars_shader);
        // Its own layout (no storage buffers, no view uniform), but the same
        // multisampled target: the tonemap draws into the existing pass, so
        // the readback path is untouched.
        let heatmap = HeatmapPipeline::new(device, TARGET_FORMAT, SAMPLE_COUNT);

        let view_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("view uniform"),
            size: std::mem::size_of::<ViewUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("view bg"),
            layout: &view_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: view_buf.as_entire_binding(),
            }],
        });

        let line_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("line uniform"),
            size: UNIFORM_ALIGN * MAX_TRACES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let line_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("line uniform bg"),
            layout: &line_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &line_buf,
                    offset: 0,
                    size: Some(std::num::NonZeroU64::new(UNIFORM_ALIGN).unwrap()),
                }),
            }],
        });

        let make_storage = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: VALUE_BUF_BYTES,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let x_buf = make_storage("line x");
        let y_buf = make_storage("line y");
        let storage_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("line storage bg"),
            layout: &storage_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: x_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: y_buf.as_entire_binding(),
                },
            ],
        });

        let belt = wgpu::util::StagingBelt::new(ctx.device.clone(), BELT_CHUNK);
        Self {
            ctx,
            line_pipeline,
            scatter_pipeline,
            bars_pipeline,
            heatmap,
            view_buf,
            view_bg,
            line_buf,
            line_bg,
            x_buf,
            y_buf,
            storage_bg,
            cache: ValueCache::new(),
            upload_x: Vec::new(),
            upload_y: Vec::new(),
            select_scratch: Vec::new(),
            belt,
            frame: None,
            pending_maps: Vec::new(),
            pending_waits: Vec::new(),
            msaa: std::collections::HashMap::default(),
        }
    }

    /// Encode and submit one plot's frame into `target`.
    ///
    /// `field` paints an intensity grid under the traces; `heatmap_state`
    /// carries the caller's own field texture and colormap across frames.
    ///
    /// Returns `true` when real work was submitted (the caller starts a
    /// readback), `false` when there was nothing to draw — every trace
    /// decimated to nothing and no field.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        target: &RenderTarget,
        view: PlotBounds,
        scale: f32,
        traces: &[LineDraw<'_>],
        field: Option<&IntensityDraw<'_>>,
        heatmap_state: &mut Option<HeatmapState>,
        theme: &Theme,
    ) -> bool {
        let msaa = msaa_view(&self.ctx.device, target.width, target.height);
        let dest = Dest {
            width: target.width,
            height: target.height,
            msaa_view: &msaa,
            resolve_view: &target.resolve_view,
            readback: Some(target),
        };
        let drew = self.submit_into(dest, view, scale, traces, field, heatmap_state, theme);
        self.submit_frame();
        drew
    }

    /// Submit everything recorded into the frame encoder in one command
    /// buffer. A no-op when nothing was drawn since the last submit.
    fn submit_frame(&mut self) {
        let Some(encoder) = self.frame.take() else {
            return;
        };
        crate::frame_stats::bump(&crate::frame_stats::SUBMITS);
        self.belt.finish();
        self.ctx.queue.submit(Some(encoder.finish()));
        self.belt.recall();
    }

    /// End the frame: submit every plot drawn since the last flush, map their
    /// readback buffers, and start their completion waits. Called from paint,
    /// which runs after every prepaint in the window has recorded its plot.
    pub(crate) fn flush(cx: &mut gpui::App) {
        // The browser can't block on `device.poll`, so there each map
        // reports its own completion and the frame waits for all of them.
        #[cfg(target_family = "wasm")]
        let mut mapped = Vec::new();
        let work = PlotGpu::with(cx, |gpu| {
            if gpu.frame.is_none() && gpu.pending_waits.is_empty() {
                return None;
            }
            gpu.submit_frame();
            for staging in gpu.pending_maps.drain(..) {
                #[cfg(target_family = "wasm")]
                {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    staging
                        .slice(..)
                        .map_async(wgpu::MapMode::Read, move |res| {
                            let _ = tx.send(res.is_ok());
                        });
                    mapped.push(rx);
                }
                #[cfg(not(target_family = "wasm"))]
                staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            }
            Some((gpu.ctx.clone(), std::mem::take(&mut gpu.pending_waits)))
        });
        let Some((ctx, waits)) = work.flatten() else {
            return;
        };
        if waits.is_empty() {
            return;
        }
        let (handles, installs): (Vec<_>, Vec<_>) =
            waits.into_iter().map(|w| (w.handle, w.install)).unzip();
        cx.spawn(async move |cx| {
            #[cfg(target_family = "wasm")]
            let frames = {
                let _ = ctx;
                let mut ok = true;
                for map in mapped {
                    ok &= map.await.unwrap_or(false);
                }
                handles
                    .into_iter()
                    .map(|h| h.complete_if(ok))
                    .collect::<Vec<_>>()
            };
            // One wait for the whole frame: a blocking task per plot had GCD
            // spinning threads up and down for every frame.
            #[cfg(not(target_family = "wasm"))]
            let frames = cx
                .background_executor()
                .spawn(async move {
                    let _ = ctx.device.poll(wgpu::PollType::wait_indefinitely());
                    handles
                        .into_iter()
                        .map(ReadbackHandle::complete)
                        .collect::<Vec<_>>()
                })
                .await;
            cx.update(|cx| {
                for (install, frame) in installs.into_iter().zip(frames) {
                    install(frame, cx);
                }
            });
        })
        .detach();
    }

    /// [`Self::submit`] into explicit attachments; the copy to the staging
    /// buffer happens only when `dest.readback` names one.
    #[allow(clippy::too_many_arguments)]
    fn submit_into(
        &mut self,
        target: Dest<'_>,
        view: PlotBounds,
        scale: f32,
        traces: &[LineDraw<'_>],
        field: Option<&IntensityDraw<'_>>,
        heatmap_state: &mut Option<HeatmapState>,
        theme: &Theme,
    ) -> bool {
        let mut encoder = self.frame.take().unwrap_or_else(|| {
            self.ctx
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("plot frame"),
                })
        });
        crate::frame_stats::bump(&crate::frame_stats::PLOT_RENDERS);
        let drew = self.record(
            &mut encoder,
            target,
            view,
            scale,
            traces,
            field,
            heatmap_state,
            theme,
        );
        self.frame = Some(encoder);
        drew
    }

    /// Record one plot's uploads and render pass into `encoder`.
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        target: Dest<'_>,
        view: PlotBounds,
        scale: f32,
        traces: &[LineDraw<'_>],
        field: Option<&IntensityDraw<'_>>,
        heatmap_state: &mut Option<HeatmapState>,
        theme: &Theme,
    ) -> bool {
        self.cache.cursor = 0;
        self.cache.epoch_x = view.min_x;
        self.cache.truncated = false;
        let pixel_budget = target.width as usize;

        let mut plans: Vec<TracePlan> = Vec::with_capacity(traces.len());
        for trace in traces {
            // Per-trace Y normalization: map [y_min, y_max] onto [0, 1].
            let y_epoch = trace.y_min;
            let y_scale = 1.0 / (trace.y_max - trace.y_min).max(1e-12);
            let plan = plan_trace(
                &mut Upload {
                    belt: &mut self.belt,
                    encoder,
                },
                &mut self.cache,
                &mut self.upload_x,
                &mut self.upload_y,
                &mut self.select_scratch,
                &self.x_buf,
                &self.y_buf,
                trace,
                view,
                y_epoch,
                y_scale,
                pixel_budget,
            );
            plans.push(plan);
        }
        if self.cache.truncated {
            tracing::debug!(
                target: "plot::capacity",
                uploaded = self.cache.cursor,
                "plot uploads clamped to buffer capacity"
            );
        }
        // A field-only frame (no traces at all) still has an image to produce.
        if plans.iter().all(|p| p.spans.is_empty()) && field.is_none() {
            return false;
        }

        // X axis uniform space: shifted by epoch and scaled by the X
        // source's scale factor (1.0 for element values, 1e-6 for µs
        // timestamps). The `x_scale_factor` of the FIRST trace whose
        // source is well-defined drives the view uniform; all real-world
        // call sites compose homogeneous traces (all time-series xor all
        // XY), so picking the first is sufficient.
        let epoch_x = self.cache.epoch_x;
        let x_scale_factor = traces
            .first()
            .map(|t| t.x.scale())
            .unwrap_or(1.0 / MICROS_PER_SEC);
        let view_min_x = ((view.min_x - epoch_x) * x_scale_factor) as f32;
        let view_max_x = ((view.max_x - epoch_x) * x_scale_factor) as f32;
        let dx = (view_max_x - view_min_x).max(1e-12);
        let scale_x = 2.0 / dx;
        // Y arrives pre-normalized to [0,1] per trace (see `LineDraw`), so the
        // view uniform maps that fixed range to clip space [-1,1] for every
        // axis: scale 2, offset -1.
        let scale_y = 2.0_f32;
        let view_uniform = ViewUniform {
            scale: [scale_x, scale_y],
            offset: [-1.0 - view_min_x * scale_x, -1.0],
            viewport: [target.width as f32, target.height as f32],
            _pad: [0.0; 2],
        };
        let mut up = Upload {
            belt: &mut self.belt,
            encoder,
        };
        up.write(&self.view_buf, 0, bytemuck::bytes_of(&view_uniform));

        // Pack every trace's uniform into one dynamic-offset buffer so
        // the whole frame goes in a single submit.
        let mut live_traces: SmallVec<[(usize, PlotStyle, &TracePlan); 8]> = SmallVec::new();
        for (i, (trace, plan)) in traces.iter().zip(plans.iter()).enumerate() {
            if plan.spans.is_empty() || i >= MAX_TRACES {
                continue;
            }
            let rgba = trace.color.to_rgb();
            let lw = match trace.style {
                PlotStyle::Bar => {
                    let visible_count = plan
                        .spans
                        .iter()
                        .map(|s| s.instance_end - s.instance_start)
                        .sum::<u32>()
                        .max(1);
                    (target.width as f32 / visible_count as f32 * 0.4).clamp(scale, 20.0 * scale)
                }
                PlotStyle::Scatter => trace.stroke_width * scale * 3.0,
                PlotStyle::Line => trace.stroke_width * scale,
            };
            let uniform = LineUniform {
                color: [rgba.r, rgba.g, rgba.b, rgba.a],
                line_width: lw,
                _pad: [0.0; 3],
            };
            up.write(
                &self.line_buf,
                i as u64 * UNIFORM_ALIGN,
                bytemuck::bytes_of(&uniform),
            );
            live_traces.push((i, trace.style, plan));
        }
        if live_traces.is_empty() && field.is_none() {
            return false;
        }

        if let Some(field) = field {
            self.heatmap.prepare(&self.ctx, heatmap_state, field, theme);
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("plot pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target.msaa_view,
                    depth_slice: None,
                    resolve_target: Some(target.resolve_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        // Only the resolve is kept; the samples stay in tile
                        // memory (the attachment is transient).
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // The field paints first so line overlays land on top of it.
            if let (Some(_), Some(state)) = (field, heatmap_state.as_ref()) {
                self.heatmap.draw(&mut pass, state);
            }

            pass.set_bind_group(0, &self.view_bg, &[]);
            pass.set_bind_group(2, &self.storage_bg, &[]);

            let mut current_pipeline: Option<PlotStyle> = None;
            for &(slot, style, plan) in &live_traces {
                if current_pipeline != Some(style) {
                    pass.set_pipeline(match style {
                        PlotStyle::Line => &self.line_pipeline,
                        PlotStyle::Scatter => &self.scatter_pipeline,
                        PlotStyle::Bar => &self.bars_pipeline,
                    });
                    current_pipeline = Some(style);
                }
                let offset = (slot as u64 * UNIFORM_ALIGN) as u32;
                pass.set_bind_group(1, &self.line_bg, &[offset]);
                for span in &plan.spans {
                    pass.draw(0..4, span.instance_start..span.instance_end);
                }
            }
        }

        if let Some(readback) = target.readback {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &readback.resolve_texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback.staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(readback.padded_bytes_per_row),
                        rows_per_image: Some(readback.height),
                    },
                },
                wgpu::Extent3d {
                    width: readback.width,
                    height: readback.height,
                    depth_or_array_layers: 1,
                },
            );
        }
        true
    }
}

/// A fast word-wise hash (FxHash's mix) for frame fingerprints: a field
/// grid can run to hundreds of thousands of floats, too many for SipHash
/// every frame.
#[derive(Default)]
struct FrameHasher(u64);

impl std::hash::Hasher for FrameHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        for &b in rest {
            self.write_u64(u64::from(b));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl AxisSource<'_> {
    /// Feed what this axis reads into a frame fingerprint: its kind, its
    /// component and that component's data generation, and any sample it
    /// was handed, so new data changes the fingerprint and nothing else does.
    fn fingerprint(&self, h: &mut FrameHasher) {
        use std::hash::Hasher;
        let component = |h: &mut FrameHasher, c: &Component| {
            h.write_u64(c.component_id.0);
            h.write_u64(c.time_series.generation());
        };
        match self {
            AxisSource::Timestamps => h.write_u64(0),
            AxisSource::Element {
                component: c,
                element_index,
            } => {
                h.write_u64(1);
                component(h, c);
                h.write_u64(*element_index as u64);
            }
            AxisSource::LatestSampleIndex { len } => {
                h.write_u64(2);
                h.write_u64(*len as u64);
            }
            AxisSource::LatestSampleElements {
                component: c,
                sample,
                len,
            } => {
                h.write_u64(3);
                component(h, c);
                h.write_u64(*len as u64);
                h.write(sample);
            }
            AxisSource::MinMax {
                component: c,
                element_index,
            } => {
                h.write_u64(4);
                component(h, c);
                h.write_u64(*element_index as u64);
            }
        }
    }
}

/// Everything a frame's pixels depend on, hashed: target size, view, theme,
/// each trace's sources (with their data generations) and styling, and the
/// field. Equal fingerprints draw identical frames, so the render is skipped.
fn frame_fingerprint(
    size: (u32, u32),
    scale: f32,
    view: PlotBounds,
    traces: &[LineDraw<'_>],
    field: Option<&IntensityDraw<'_>>,
    theme: &Arc<Theme>,
) -> u64 {
    use std::hash::Hasher;
    let mut h = FrameHasher::default();
    h.write_u64(u64::from(size.0) << 32 | u64::from(size.1));
    h.write_u64(u64::from(scale.to_bits()));
    let (a, b, c, d) = view.bits();
    for w in [a, b, c, d] {
        h.write_u64(w);
    }
    h.write_u64(Arc::as_ptr(theme) as usize as u64);
    let hsla = |h: &mut FrameHasher, c: Hsla| {
        for f in [c.h, c.s, c.l, c.a] {
            h.write_u64(u64::from(f.to_bits()));
        }
    };
    for t in traces {
        t.x.fingerprint(&mut h);
        t.y.fingerprint(&mut h);
        h.write_u64(t.y_min.to_bits());
        h.write_u64(t.y_max.to_bits());
        h.write_u64(t.style as u64);
        hsla(&mut h, t.color);
        h.write_u64(u64::from(t.stroke_width.to_bits()));
        match t.x_clip {
            Some((lo, hi)) => [1, lo.to_bits(), hi.to_bits()].map(|w| h.write_u64(w)),
            None => [0; 3].map(|w| h.write_u64(w)),
        };
        match t.time_clip {
            Some((lo, hi)) => [1, lo as u64, hi as u64].map(|w| h.write_u64(w)),
            None => [0; 3].map(|w| h.write_u64(w)),
        };
    }
    if let Some(f) = field {
        h.write(bytemuck::cast_slice(f.grid));
        h.write_u64(u64::from(f.cols) << 32 | u64::from(f.rows));
        for v in [f.lo, f.hi, f.gain, f.row_view.0, f.row_view.1] {
            h.write_u64(u64::from(v.to_bits()));
        }
        h.write_u64(f.scale as u64);
        h.write_u64(f.colormap as u64);
        hsla(&mut h, f.trace_color);
    }
    h.finish()
}

/// The attachments one frame draws into.
struct Dest<'a> {
    width: u32,
    height: u32,
    msaa_view: &'a wgpu::TextureView,
    resolve_view: &'a wgpu::TextureView,
    /// The readback target whose staging buffer receives a copy of the
    /// resolved frame; `None` when the resolve view is itself what's shown.
    readback: Option<&'a RenderTarget>,
}

/// Caller-local render state: target, blitted frame, and the in-flight
/// flag that back-pressures submissions while a readback is outstanding.
pub(crate) struct PlotRenderState {
    target: Option<Target>,
    current_frame: Option<PlotFrame>,
    /// The view `current_frame` was drawn at.
    frame_view: Option<PlotView>,
    /// The view of the latest render request, drawn or not: where paint
    /// places `current_frame` until that request's frame replaces it.
    view: Option<PlotView>,
    pending_release: Option<Arc<RenderImage>>,
    in_flight: Arc<AtomicBool>,
    degraded: bool,
    generation: u64,
    /// Fingerprint of the last frame submitted (or found empty): a render
    /// request with the same one would redraw identical pixels, so it is
    /// skipped. This is what keeps a frame landing — which notifies its
    /// plot so the new image paints — from starting another render.
    drawn: Option<u64>,
    /// The canvas should ask for another frame: a render was wanted but
    /// couldn't start (every surface still on screen), or it changed
    /// `degraded` after the view was laid out.
    retry: bool,
    /// Intensity-field texture and colormap, allocated on the first frame
    /// that draws one. Per caller, like `target`, since the field is sized to
    /// that caller's grid.
    heatmap: Option<HeatmapState>,
    /// The last paint: the view its frame was drawn at, the view it was
    /// placed under, and the canvas and image rects.
    #[cfg(test)]
    pub(crate) painted: Option<(PlotView, PlotView, Bounds<Pixels>, Bounds<Pixels>)>,
}

impl Default for PlotRenderState {
    fn default() -> Self {
        Self {
            target: None,
            current_frame: None,
            frame_view: None,
            view: None,
            pending_release: None,
            in_flight: Arc::new(AtomicBool::new(false)),
            degraded: false,
            generation: 0,
            drawn: None,
            retry: false,
            heatmap: None,
            #[cfg(test)]
            painted: None,
        }
    }
}

impl PlotRenderState {
    /// Submit a frame for this plot.
    ///
    /// Returns `None` when the frame is already installed (it resolves into a
    /// texture gpui samples), a prior readback is still in flight, the GPU
    /// context is unavailable, the bounds are degenerate, or every trace
    /// decimated to nothing. [`PlotGpu`] is lazy-initialized on the first
    /// call that reaches wgpu.
    pub(crate) fn render(
        &mut self,
        cx: &mut gpui::App,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        view: PlotBounds,
        traces: &[LineDraw<'_>],
    ) -> Option<ReadbackHandle> {
        self.render_placed(cx, bounds, scale_factor, view, view.into(), traces, None)
    }

    /// [`Self::render`] plus an intensity field painted under the traces.
    ///
    /// A frame may carry only a field: the spectrogram has no lines at all.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_with_field(
        &mut self,
        cx: &mut gpui::App,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        view: PlotBounds,
        traces: &[LineDraw<'_>],
        field: Option<&IntensityDraw<'_>>,
    ) -> Option<ReadbackHandle> {
        self.render_placed(cx, bounds, scale_factor, view, view.into(), traces, field)
    }

    /// [`Self::render_with_field`] for a plot whose screen view isn't `view`
    /// itself: a multi-axis plot hands the GPU normalized Y, while
    /// `placement` carries each axis's real range so paint can follow a
    /// change on any of them.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_placed(
        &mut self,
        cx: &mut gpui::App,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
        view: PlotBounds,
        placement: PlotView,
        traces: &[LineDraw<'_>],
        field: Option<&IntensityDraw<'_>>,
    ) -> Option<ReadbackHandle> {
        // Recorded even while a readback is in flight: the frame on screen
        // moves to this view until one drawn at it lands.
        self.view = Some(placement.clone());
        if self.in_flight.load(Ordering::Acquire) {
            return None;
        }
        self.retry = false;
        let scale = scale_factor.max(1.0);
        let width = ((f32::from(bounds.size.width) * scale).round() as u32).max(1);
        let height = ((f32::from(bounds.size.height) * scale).round() as u32).max(1);
        if traces.is_empty() && field.is_none() {
            self.degraded = false;
            self.clear_frame();
            self.drawn = None;
            return None;
        }
        let theme = metor_gpui::theme(cx);
        let fingerprint = frame_fingerprint((width, height), scale, view, traces, field, &theme);
        if self.drawn == Some(fingerprint) {
            crate::frame_stats::bump(&crate::frame_stats::PLOT_SKIPS);
            return None;
        }

        PlotGpu::with_or_init(cx, |gpu| {
            if self
                .target
                .as_ref()
                .is_none_or(|t| t.size() != (width, height))
            {
                self.target = Some(Target::new(&gpu.ctx, width, height));
            }
            let device = gpu.ctx.device.clone();
            if gpu.msaa.len() >= MSAA_SIZES && !gpu.msaa.contains_key(&(width, height)) {
                gpu.msaa.clear();
            }
            let msaa = gpu
                .msaa
                .entry((width, height))
                .or_insert_with(|| msaa_view(&device, width, height))
                .clone();
            #[cfg(target_family = "wasm")]
            let texture;
            let (dest, pending) = match self.target.as_mut()? {
                Target::Readback(target) => (
                    Dest {
                        width,
                        height,
                        msaa_view: &msaa,
                        resolve_view: &target.resolve_view,
                        readback: Some(&*target),
                    },
                    Pending::Readback {
                        staging: target.staging.clone(),
                        padded_bytes_per_row: target.padded_bytes_per_row,
                    },
                ),
                #[cfg(target_os = "macos")]
                Target::Surface(target) => {
                    // Every buffer still on screen or queued in gpui: try
                    // again next frame.
                    let Some((resolve_view, surface)) = target.pool.acquire(&device) else {
                        self.retry = true;
                        return None;
                    };
                    (
                        Dest {
                            width,
                            height,
                            msaa_view: &msaa,
                            resolve_view,
                            readback: None,
                        },
                        Pending::Surface(surface),
                    )
                }
                #[cfg(target_family = "wasm")]
                Target::Texture(pool) => {
                    let Some(free) = pool.acquire(&device) else {
                        self.retry = true;
                        return None;
                    };
                    texture = free;
                    (
                        Dest {
                            width,
                            height,
                            msaa_view: &msaa,
                            resolve_view: &texture,
                            readback: None,
                        },
                        Pending::Texture(texture.clone()),
                    )
                }
            };
            let mut heatmap = self.heatmap.take();
            let drew = gpu.submit_into(
                dest,
                view,
                scale,
                traces,
                field,
                &mut heatmap,
                theme.as_ref(),
            );
            self.heatmap = heatmap;
            self.drawn = Some(fingerprint);
            if !drew {
                self.clear_frame();
                return None;
            }
            self.in_flight.store(true, Ordering::Release);
            match &pending {
                Pending::Readback { staging, .. } => gpu.pending_maps.push(staging.clone()),
                #[cfg(target_os = "macos")]
                Pending::Surface(_) => {}
                #[cfg(target_family = "wasm")]
                Pending::Texture(_) => {}
            }
            let handle = ReadbackHandle {
                pending,
                width,
                height,
                in_flight: self.in_flight.clone(),
                truncated: gpu.cache.truncated,
                generation: self.generation,
                view: placement,
            };
            // Submitted ahead of the window that paints it, so it can be
            // shown now rather than a frame later.
            #[cfg(target_family = "wasm")]
            if matches!(handle.pending, Pending::Texture(_)) {
                let (view, truncated) = (handle.view.clone(), handle.truncated);
                // The badge was laid out before this frame was drawn.
                self.retry = truncated != self.degraded;
                if let Some(frame) = handle.complete_if(true) {
                    self.set_frame(frame, view, truncated);
                }
                return None;
            }
            Some(handle)
        })
        .flatten()
    }

    /// Install a newly-read frame and park the previous one for release.
    pub(crate) fn set_frame(&mut self, frame: PlotFrame, view: PlotView, truncated: bool) {
        if let Some(PlotFrame::Image(old)) = self.current_frame.replace(frame) {
            self.pending_release = Some(old);
        }
        self.frame_view = Some(view);
        self.degraded = truncated;
    }

    pub(crate) fn clear_frame(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.frame_view = None;
        if let Some(PlotFrame::Image(old)) = self.current_frame.take() {
            self.pending_release = Some(old);
        }
    }

    /// Another frame is needed; see the `retry` field.
    pub(crate) fn wants_retry(&self) -> bool {
        self.retry
    }

    /// Submit every plot recorded this frame; see [`PlotGpu::flush`].
    pub(crate) fn flush(cx: &mut gpui::App) {
        PlotGpu::flush(cx);
    }

    pub(crate) fn current_frame(&self) -> Option<PlotFrame> {
        self.current_frame.clone()
    }

    /// Where to paint `current_frame` on a canvas at `bounds`: under the
    /// latest requested view rather than the one it was drawn at, so a pan
    /// or zoom moves what is drawn at once and the fresh frame only fills
    /// in what was off screen.
    pub(crate) fn placement(
        &mut self,
        bounds: Bounds<Pixels>,
        scale_factor: f32,
    ) -> Bounds<Pixels> {
        let (Some(drawn), Some(current)) = (&self.frame_view, &self.view) else {
            return bounds;
        };
        let rect = placed(bounds, scale_factor, drawn, current);
        #[cfg(test)]
        {
            self.painted = Some((drawn.clone(), current.clone(), bounds, rect));
        }
        rect
    }

    /// True when the displayed frame had uploads clamped by buffer
    /// capacity — the plot is showing fewer samples than the view holds.
    pub(crate) fn degraded(&self) -> bool {
        self.degraded
    }

    /// Take the previous frame so the caller can pass it to
    /// [`crate::atlas::release_image`], which needs `&mut Window` access only
    /// available inside the prepaint closure.
    pub(crate) fn take_pending_release(&mut self) -> Option<Arc<RenderImage>> {
        self.pending_release.take()
    }
}

/// Where a frame drawn at `drawn` across `bounds` lies under `current`.
///
/// X always follows. Y follows when every axis moved the frame the same way
/// (a plot-wide pan or zoom); a drag on one axis of several moves only that
/// axis's traces, which no single rect can show, so the frame holds still
/// vertically until its replacement lands. An unscaled shift snaps to whole
/// device pixels so the lines stay sharp while they slide.
fn placed(
    bounds: Bounds<Pixels>,
    scale_factor: f32,
    drawn: &PlotView,
    current: &PlotView,
) -> Bounds<Pixels> {
    let s = f64::from(scale_factor.max(1.0));
    let device = |v: Pixels| f64::from(f32::from(v)) * s;
    let (bx, by) = (device(bounds.origin.x), device(bounds.origin.y));
    let (bw, bh) = (device(bounds.size.width), device(bounds.size.height));
    // `(start, len)` of a drawn range `d` on a screen span `(o, len)` that
    // now shows `c`; `flip` for Y, whose screen origin is the range's top.
    let span = |d: (f64, f64), c: (f64, f64), o: f64, len: f64, flip: bool| {
        let (dw, cw) = (d.1 - d.0, c.1 - c.0);
        if !(dw > 0.0 && cw > 0.0) {
            return None;
        }
        let start = if flip { c.1 - d.1 } else { d.0 - c.0 };
        let (mut at, size) = (o + start / cw * len, len * dw / cw);
        if (size - len).abs() < 1e-6 * len {
            at = at.round();
        }
        (at.is_finite() && size.is_finite()).then_some((at, size))
    };
    let Some((x, w)) = span(drawn.x, current.x, bx, bw, false) else {
        return bounds;
    };
    let mut ys = drawn
        .axes
        .iter()
        .zip(&current.axes)
        .map(|(&d, &c)| span(d, c, by, bh, true));
    let first = ys.next().flatten();
    let (y, h) = match first {
        Some((y0, h0))
            if drawn.axes.len() == current.axes.len()
                && ys.all(|a| {
                    a.is_some_and(|(y, h)| (y - y0).abs() < 0.5 && (h - h0).abs() < 0.5)
                }) =>
        {
            (y0, h0)
        }
        _ => (by, bh),
    };
    let px_of = |v: f64| px((v / s) as f32);
    Bounds::new(point(px_of(x), px_of(y)), size(px_of(w), px_of(h)))
}

/// `None` when the staging buffer never mapped (the device was lost or
/// `map_async` failed), so the frame is skipped rather than painted stale.
fn read_mapped_bytes(
    staging: &wgpu::Buffer,
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
) -> Option<Vec<u8>> {
    let slice = staging.slice(..);
    let unpadded_row = width as usize * 4;
    let padded_row = padded_bytes_per_row as usize;
    let mut out = Vec::with_capacity(unpadded_row * height as usize);
    let view = slice
        .get_mapped_range()
        .inspect_err(|e| tracing::warn!(%e, "plot readback buffer not mapped"))
        .ok()?;
    for row in 0..height as usize {
        let start = row * padded_row;
        out.extend_from_slice(&view[start..start + unpadded_row]);
    }
    drop(view);
    Some(out)
}

/// Contiguous run of samples in the shared x/y storage buffers that one
/// draw call renders. The range goes to `draw` as `first_instance..end`,
/// and `instance_index` (which includes `first_instance`) addresses the
/// storage buffers directly — uploads are always sequential, so no
/// indirection buffer is needed.
struct DrawSpan {
    instance_start: u32,
    instance_end: u32,
}

struct TracePlan {
    spans: Vec<DrawSpan>,
}

/// View over one node, decoupled from `TimeSeriesNodeSlice` so the same
/// upload helper can serve time-series traces (which carry a view-culled
/// slice) and XY traces (which walk full nodes, possibly capped to the
/// shorter of the X/Y component's joint length).
///
/// Owns its underlying slice (cheap: an `Arc` plus a range) so the
/// computed start/end indices don't depend on borrowing across iterators.
struct NodeView {
    slice: TimeSeriesNodeSlice,
    /// Index into `slice.full_timestamps()` where the visible window begins.
    visible_start: usize,
    /// Number of samples in the visible window (already capped where applicable).
    visible_len: usize,
}

impl NodeView {
    fn from_slice(slice: TimeSeriesNodeSlice) -> Self {
        let visible = slice.timestamps();
        let full = slice.full_timestamps();
        let visible_start = if visible.is_empty() {
            0
        } else {
            unsafe { visible.as_ptr().offset_from(full.as_ptr()).max(0) as usize }
        };
        let visible_len = visible.len();
        Self {
            slice,
            visible_start,
            visible_len,
        }
    }

    /// Build a view over a full-extent slice, capping the visible window
    /// at `cap` samples. Used by XY traces where the X and Y components'
    /// node lengths must be paired at `min(len_x, len_y)`.
    fn from_full_slice_capped(slice: TimeSeriesNodeSlice, cap: usize) -> Self {
        let visible_len = slice.timestamps().len().min(cap);
        Self {
            slice,
            visible_start: 0,
            visible_len,
        }
    }

    fn full_timestamps(&self) -> &[Timestamp] {
        self.slice.full_timestamps()
    }

    fn full_data(&self) -> &[u8] {
        self.slice.full_data()
    }

    fn visible_start(&self) -> usize {
        self.visible_start
    }

    fn visible_end(&self) -> usize {
        self.visible_start + self.visible_len
    }

    fn visible_len(&self) -> usize {
        self.visible_len
    }
}

/// Walk one trace's visible nodes, decimate, upload to the value cache,
/// and emit draw spans over the uploaded ranges.
#[allow(clippy::too_many_arguments)]
fn plan_trace(
    up: &mut Upload<'_>,
    cache: &mut ValueCache,
    upload_x: &mut Vec<f32>,
    upload_y: &mut Vec<f32>,
    select_scratch: &mut Vec<u32>,
    x_buf: &wgpu::Buffer,
    y_buf: &wgpu::Buffer,
    trace: &LineDraw<'_>,
    view: PlotBounds,
    y_epoch: f64,
    y_scale: f64,
    pixel_budget: usize,
) -> TracePlan {
    let mut spans = Vec::new();
    if pixel_budget == 0 {
        return TracePlan { spans };
    }

    // List-plot path: read one latest sample's vector elements rather
    // than walking nodes over time. Bypasses the NodePair pipeline since
    // the source byte layout is a single sample of `len * prim_size`
    // bytes — striding by element offset, not sample offset.
    if let (
        AxisSource::LatestSampleIndex { len: x_len },
        AxisSource::LatestSampleElements {
            component,
            sample,
            len: y_len,
            ..
        },
    ) = (&trace.x, &trace.y)
    {
        let len = (*x_len).min(*y_len);
        return plan_list_trace(
            up,
            cache,
            upload_x,
            upload_y,
            x_buf,
            y_buf,
            component,
            sample,
            len,
            trace.style,
            y_epoch,
            y_scale,
            pixel_budget,
        );
    }

    if let AxisSource::MinMax {
        component,
        element_index,
        ..
    } = &trace.y
    {
        return plan_min_max_trace(
            up,
            cache,
            upload_x,
            upload_y,
            x_buf,
            y_buf,
            component,
            *element_index,
            view,
            y_epoch,
            y_scale,
            pixel_budget,
        );
    }

    let (cull_min_x, cull_max_x) = match trace.x_clip {
        Some((lo, hi)) => (lo.max(view.min_x), hi.min(view.max_x)),
        None => (view.min_x, view.max_x),
    };
    if cull_max_x <= cull_min_x {
        return TracePlan { spans };
    }

    // Build the per-axis node lists. Time-series uses time-range culling
    // on the Y axis's component; XY pairs nodes by stack index across two
    // components.
    let pairs: Vec<NodePair> = match (&trace.x, &trace.y) {
        (AxisSource::Timestamps, AxisSource::Element { component, .. }) => {
            let start = Timestamp(cull_min_x as i64);
            let end = Timestamp(cull_max_x as i64);
            let Some(slice) = component.time_series.get_range(start..end) else {
                return TracePlan { spans };
            };
            slice
                .as_iter()
                .map(|node| NodePair {
                    x: NodeView::from_slice(node.clone()),
                    y: NodeView::from_slice(node),
                })
                .collect()
        }
        (
            AxisSource::Element {
                component: comp_x, ..
            },
            AxisSource::Element {
                component: comp_y, ..
            },
        ) => {
            // AtomicStack iterates newest-first; collect both, pair by
            // stack index so identical-cadence components line up at the
            // node level. Mismatched lengths truncate to the shorter list
            // — this is the user-stated "assume samples are aligned"
            // mode; resampling is a follow-up.
            let xs: Vec<_> = comp_x.time_series.iter_node_slices().collect();
            let ys: Vec<_> = comp_y.time_series.iter_node_slices().collect();
            let n = xs.len().min(ys.len());
            xs.into_iter()
                .zip(ys)
                .take(n)
                .map(|(xn, yn)| {
                    let cap = xn.timestamps().len().min(yn.timestamps().len());
                    let mut x = NodeView::from_full_slice_capped(xn, cap);
                    let mut y = NodeView::from_full_slice_capped(yn, cap);
                    if let Some((start, end)) = trace.time_clip {
                        let lo = x.full_timestamps()[..cap]
                            .partition_point(|t| t.0 < start)
                            .max(y.full_timestamps()[..cap].partition_point(|t| t.0 < start));
                        let hi = x.full_timestamps()[..cap]
                            .partition_point(|t| t.0 < end)
                            .min(y.full_timestamps()[..cap].partition_point(|t| t.0 < end));
                        x.visible_start = lo;
                        y.visible_start = lo;
                        x.visible_len = hi.saturating_sub(lo);
                        y.visible_len = x.visible_len;
                    }
                    NodePair { x, y }
                })
                .collect()
        }
        _ => return TracePlan { spans },
    };

    let total: usize = pairs.iter().map(|p| p.y.visible_len()).sum();
    if total == 0 {
        return TracePlan { spans };
    }

    for pair in pairs.iter().rev() {
        let visible_len = pair.y.visible_len();
        if visible_len == 0 {
            continue;
        }
        let Some(stride) = node_stride(visible_len, total, pixel_budget) else {
            continue;
        };
        let upload_stride = quantize_stride(stride);

        // Extend one sample past each boundary so segments crossing the
        // edge are drawn and clipped by the GPU rather than dropped.
        // Only meaningful for view-culled time-series traces. For XY,
        // `visible_end` is `min(x_node_len, y_node_len)` and the +1
        // would invent a cross-component pair `(X[last_x], Y[cap])`
        // when nodes have unequal fill rates (24-byte Vec3 seals at
        // ~1.4M while paired Scalar seals at 4M).
        let extend_boundaries = matches!((&trace.x, &trace.y), (AxisSource::Timestamps, _),);
        let (ext_start_idx, ext_end_idx) = if extend_boundaries {
            (
                pair.y.visible_start().saturating_sub(1),
                (pair.y.visible_end() + 1).min(pair.y.full_timestamps().len()),
            )
        } else {
            (pair.y.visible_start(), pair.y.visible_end())
        };

        let lod_start = ext_start_idx / upload_stride;
        let full_decimated = pair.y.full_timestamps().len().div_ceil(upload_stride);
        let lod_end = ext_end_idx.div_ceil(upload_stride).min(full_decimated);

        let Some((chunk_offset, count)) = upload_pair(
            up,
            cache,
            upload_x,
            upload_y,
            select_scratch,
            x_buf,
            y_buf,
            &pair.x,
            &pair.y,
            &trace.x,
            &trace.y,
            y_epoch,
            y_scale,
            upload_stride,
            lod_start,
            lod_end,
            ext_start_idx,
            ext_end_idx,
        ) else {
            continue;
        };

        let is_line = matches!(trace.style, PlotStyle::Line);
        let min_for_draw = if is_line { 2u32 } else { 1 };
        if count >= min_for_draw {
            // Line instances draw the segment (i, i+1), so the last
            // sample anchors the previous instance rather than its own.
            let instance_end = if is_line {
                chunk_offset + count - 1
            } else {
                chunk_offset + count
            };
            spans.push(DrawSpan {
                instance_start: chunk_offset,
                instance_end,
            });
        }
    }

    TracePlan { spans }
}

struct NodePair {
    x: NodeView,
    y: NodeView,
}

/// Min/max LoD path: two points per bucket, `(ts, min)` then `(ts, max)`,
/// drawn as one zigzag line so each column spans its bucket's extremes.
/// Bypasses the NodePair pipeline — bucket samples need their min and max
/// elements read together, and folding adjacent buckets (min-of-mins /
/// max-of-maxs) is the exact decimation, so over-budget views stride-fold
/// instead of point-sampling. NaN buckets (no finite source sample) split
/// the line, so coverage holes render as holes rather than interpolating
/// across.
#[allow(clippy::too_many_arguments)]
fn plan_min_max_trace(
    up: &mut Upload<'_>,
    cache: &mut ValueCache,
    upload_x: &mut Vec<f32>,
    upload_y: &mut Vec<f32>,
    x_buf: &wgpu::Buffer,
    y_buf: &wgpu::Buffer,
    component: &Component,
    element_index: usize,
    view: PlotBounds,
    y_epoch: f64,
    y_scale: f64,
    pixel_budget: usize,
) -> TracePlan {
    let mut spans = Vec::new();
    if pixel_budget == 0 {
        return TracePlan { spans };
    }
    // Schema is [2, ..source shape]: minima first, then maxima.
    let n_elements = component
        .schema
        .dim
        .iter()
        .skip(1)
        .product::<usize>()
        .max(1);
    let sample_size = component.schema.size();
    let min_offset = element_index * size_of::<f32>();
    let max_offset = (n_elements + element_index) * size_of::<f32>();
    if max_offset + size_of::<f32>() > sample_size {
        return TracePlan { spans };
    }
    let Some(slice) = component
        .time_series
        .get_range(Timestamp(view.min_x as i64)..Timestamp(view.max_x as i64))
    else {
        return TracePlan { spans };
    };
    let node_slices: Vec<_> = slice.as_iter().collect();
    let total: usize = node_slices.iter().map(|s| s.timestamps().len()).sum();
    if total == 0 {
        return TracePlan { spans };
    }
    let stride = (total * 2).div_ceil(pixel_budget).max(1);

    let epoch_x = cache.epoch_x;
    let scale_x = 1.0 / MICROS_PER_SEC;
    upload_x.clear();
    upload_y.clear();
    // Point ranges of contiguous finite runs; each becomes one DrawSpan.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut run_start = 0u32;
    // Fold accumulator over `stride` adjacent buckets.
    let mut folded = 0usize;
    let mut fold_min = f32::INFINITY;
    let mut fold_max = f32::NEG_INFINITY;
    let mut fold_first_ts = 0i64;
    let mut fold_last_ts = 0i64;

    fn flush_fold(
        upload_x: &mut Vec<f32>,
        upload_y: &mut Vec<f32>,
        folded: &mut usize,
        fold_min: &mut f32,
        fold_max: &mut f32,
        first_ts: i64,
        last_ts: i64,
        epoch_x: f64,
        scale_x: f64,
        y_epoch: f64,
        y_scale: f64,
    ) {
        if *folded == 0 {
            return;
        }
        let ts = (first_ts + last_ts) / 2;
        let x = ((ts as f64 - epoch_x) * scale_x) as f32;
        upload_x.push(x);
        upload_x.push(x);
        upload_y.push(((*fold_min as f64 - y_epoch) * y_scale) as f32);
        upload_y.push(((*fold_max as f64 - y_epoch) * y_scale) as f32);
        *folded = 0;
        *fold_min = f32::INFINITY;
        *fold_max = f32::NEG_INFINITY;
    }

    // Newest-first node order, reversed so the zigzag runs left to right.
    for node_slice in node_slices.iter().rev() {
        let timestamps = node_slice.timestamps();
        let data = node_slice.data();
        for (i, ts) in timestamps.iter().enumerate() {
            let base = i * sample_size;
            let (Some(min_bytes), Some(max_bytes)) = (
                data.get(base + min_offset..base + min_offset + size_of::<f32>()),
                data.get(base + max_offset..base + max_offset + size_of::<f32>()),
            ) else {
                continue;
            };
            let bucket_min = f32::from_le_bytes(min_bytes.try_into().expect("sliced to 4"));
            let bucket_max = f32::from_le_bytes(max_bytes.try_into().expect("sliced to 4"));
            if !(bucket_min.is_finite() && bucket_max.is_finite()) {
                flush_fold(
                    upload_x,
                    upload_y,
                    &mut folded,
                    &mut fold_min,
                    &mut fold_max,
                    fold_first_ts,
                    fold_last_ts,
                    epoch_x,
                    scale_x,
                    y_epoch,
                    y_scale,
                );
                let count = upload_x.len() as u32;
                if count - run_start >= 2 {
                    runs.push((run_start, count - run_start));
                }
                run_start = count;
                continue;
            }
            if folded == 0 {
                fold_first_ts = ts.0;
            }
            fold_last_ts = ts.0;
            fold_min = fold_min.min(bucket_min);
            fold_max = fold_max.max(bucket_max);
            folded += 1;
            if folded >= stride {
                flush_fold(
                    upload_x,
                    upload_y,
                    &mut folded,
                    &mut fold_min,
                    &mut fold_max,
                    fold_first_ts,
                    fold_last_ts,
                    epoch_x,
                    scale_x,
                    y_epoch,
                    y_scale,
                );
            }
        }
    }
    flush_fold(
        upload_x,
        upload_y,
        &mut folded,
        &mut fold_min,
        &mut fold_max,
        fold_first_ts,
        fold_last_ts,
        epoch_x,
        scale_x,
        y_epoch,
        y_scale,
    );
    let count = upload_x.len() as u32;
    if count - run_start >= 2 {
        runs.push((run_start, count - run_start));
    }

    let available = VALUE_CAPACITY - cache.cursor;
    let total = (upload_x.len() as u32).min(available);
    if total < upload_x.len() as u32 {
        cache.truncated = true;
        upload_x.truncate(total as usize);
        upload_y.truncate(total as usize);
    }
    if total == 0 {
        return TracePlan { spans };
    }

    let byte_offset = cache.cursor as u64 * 4;
    up.write(x_buf, byte_offset, bytemuck::cast_slice(upload_x));
    up.write(y_buf, byte_offset, bytemuck::cast_slice(upload_y));
    let chunk_offset = cache.cursor;
    cache.cursor += total;

    for (first, len) in runs {
        if first >= total {
            break;
        }
        let len = len.min(total - first);
        if len < 2 {
            continue;
        }
        spans.push(DrawSpan {
            instance_start: chunk_offset + first,
            instance_end: chunk_offset + first + len - 1,
        });
    }

    TracePlan { spans }
}

/// Upload one node-pair's decimated samples into the X/Y storage buffers.
///
/// Time-series traces with a real stride decimate by min-max selection —
/// each bin contributes its extreme samples so peaks survive — while
/// other sources point-sample. Uploads clamp to the shared buffer
/// capacity instead of vanishing; a clamp flags `cache.truncated`.
///
/// `sample_start..sample_end` is the boundary-extended visible window in
/// raw sample indices; the min-max path anchors its selection to those
/// exact samples so the drawn line always runs through the plot edges.
#[allow(clippy::too_many_arguments)]
fn upload_pair(
    up: &mut Upload<'_>,
    cache: &mut ValueCache,
    scratch_x: &mut Vec<f32>,
    scratch_y: &mut Vec<f32>,
    select_scratch: &mut Vec<u32>,
    x_buf: &wgpu::Buffer,
    y_buf: &wgpu::Buffer,
    x_node: &NodeView,
    y_node: &NodeView,
    x_source: &AxisSource<'_>,
    y_source: &AxisSource<'_>,
    y_epoch: f64,
    y_scale: f64,
    lod_stride: usize,
    lod_start: usize,
    lod_end: usize,
    sample_start: usize,
    sample_end: usize,
) -> Option<(u32, u32)> {
    if lod_end <= lod_start {
        return None;
    }
    let available = (VALUE_CAPACITY - cache.cursor) as usize;
    let epoch_x = cache.epoch_x;

    let minmax_y = match (x_source, y_source) {
        (
            AxisSource::Timestamps,
            AxisSource::Element {
                component,
                element_index,
                ..
            },
        ) if lod_stride > 1 => Some((&component.schema, *element_index)),
        _ => None,
    };

    let count = if let Some((schema, element_index)) = minmax_y {
        let data = y_node.full_data();
        select_minmax_indices(
            schema,
            data,
            element_index,
            lod_stride,
            lod_start,
            lod_end,
            select_scratch,
        );
        // Bin extremes rarely land on the window's boundary samples, so
        // without explicit anchors the line stops up to a bin short of the
        // plot edge. Prepend/append the exact boundary samples (kept in
        // ascending order) so the edge segments exist and get GPU-clipped.
        let elem_size = schema.size().max(1);
        let max_sample = (data.len() / elem_size).min(y_node.full_timestamps().len());
        if max_sample > 0 {
            let anchor_end = (sample_end.min(max_sample)).saturating_sub(1) as u32;
            let anchor_start = (sample_start.min(max_sample - 1)) as u32;
            if let Some(&first) = select_scratch.first()
                && anchor_start < first
            {
                select_scratch.insert(0, anchor_start);
            }
            if let Some(&last) = select_scratch.last()
                && anchor_end > last
            {
                select_scratch.push(anchor_end);
            }
        }
        if select_scratch.len() > available {
            cache.truncated = true;
            select_scratch.truncate(available);
        }
        if select_scratch.is_empty() {
            return None;
        }
        let timestamps = y_node.full_timestamps();
        scratch_x.clear();
        scratch_x.reserve(select_scratch.len());
        for &src in select_scratch.iter() {
            let src = (src as usize).min(timestamps.len().saturating_sub(1));
            let raw = timestamps.get(src).map(|t| t.0 as f64).unwrap_or(0.0);
            scratch_x.push(((raw - epoch_x) * x_source.scale()) as f32);
        }
        scratch_y.clear();
        scratch_y.reserve(select_scratch.len());
        for &src in select_scratch.iter() {
            let v = read_element_f64(schema, data, src as usize, element_index).unwrap_or(0.0);
            scratch_y.push(((v - y_epoch) * y_scale) as f32);
        }
        select_scratch.len() as u32
    } else {
        let want = lod_end - lod_start;
        let take = want.min(available);
        if take < want {
            cache.truncated = true;
        }
        if take == 0 {
            return None;
        }
        let lod_end = lod_start + take;
        materialize_axis(
            x_source,
            x_node,
            lod_stride,
            lod_start,
            lod_end,
            epoch_x,
            x_source.scale(),
            scratch_x,
        );
        // Y is shifted by the axis minimum and scaled by 1/(max-min) so it
        // lands in [0,1]; the view uniform then maps that to clip space.
        materialize_axis(
            y_source, y_node, lod_stride, lod_start, lod_end, y_epoch, y_scale, scratch_y,
        );
        take as u32
    };

    let byte_offset = cache.cursor as u64 * 4;
    up.write(x_buf, byte_offset, bytemuck::cast_slice(scratch_x));
    up.write(y_buf, byte_offset, bytemuck::cast_slice(scratch_y));

    let offset = cache.cursor;
    cache.cursor += count;
    Some((offset, count))
}

/// Samples examined per decimation bin when hunting extremes. Bounds the
/// per-frame scan cost: a full sweep of every visible sample would make
/// zoomed-out frames O(data), while probing misses only features narrower
/// than `stride / MINMAX_BIN_PROBES` samples.
const MINMAX_BIN_PROBES: usize = 32;

/// Pick each bin's extreme samples: for bin `di` covering source samples
/// `[di*stride, (di+1)*stride)`, probe up to [`MINMAX_BIN_PROBES`] evenly
/// spaced candidates and emit the argmin and argmax in source order. The
/// result is an index list (≤ 2 per bin, deduplicated) that the caller
/// materializes for both axes, keeping `(x, y)` pairs honest.
fn select_minmax_indices(
    schema: &ComponentSchema,
    data: &[u8],
    element_index: usize,
    stride: usize,
    lod_start: usize,
    lod_end: usize,
    out: &mut Vec<u32>,
) {
    out.clear();
    let elem_size = schema.size();
    let max_sample = data.len().checked_div(elem_size).unwrap_or(0);
    if max_sample == 0 {
        return;
    }
    out.reserve((lod_end - lod_start) * 2);
    let probe_step = (stride / MINMAX_BIN_PROBES).max(1);
    for di in lod_start..lod_end {
        let bin_start = (di * stride).min(max_sample - 1);
        let bin_end = ((di + 1) * stride).min(max_sample);
        let mut lo: (f64, usize) = (f64::INFINITY, bin_start);
        let mut hi: (f64, usize) = (f64::NEG_INFINITY, bin_start);
        let mut src = bin_start;
        while src < bin_end {
            let v = read_element_f64(schema, data, src, element_index).unwrap_or(0.0);
            if v < lo.0 {
                lo = (v, src);
            }
            if v > hi.0 {
                hi = (v, src);
            }
            src += probe_step;
        }
        let (first, second) = if lo.1 <= hi.1 {
            (lo.1, hi.1)
        } else {
            (hi.1, lo.1)
        };
        out.push(first as u32);
        if second != first {
            out.push(second as u32);
        }
    }
}

/// Materialize one axis's strided samples as `f32` in shifted plot space.
///
/// The output value is `(raw - epoch) * source.scale()`, written into
/// `out`. Raw timestamp axes pick up a 1e-6 scaling so microsecond
/// timestamps land in seconds and f32 storage retains precision over
/// long durations.
#[allow(clippy::too_many_arguments)]
fn materialize_axis(
    source: &AxisSource<'_>,
    node: &NodeView,
    lod_stride: usize,
    lod_start: usize,
    lod_end: usize,
    epoch: f64,
    scale: f64,
    out: &mut Vec<f32>,
) {
    out.clear();
    out.reserve(lod_end - lod_start);
    match source {
        AxisSource::Timestamps => {
            let ts = node.full_timestamps();
            if ts.is_empty() {
                for _ in lod_start..lod_end {
                    out.push(0.0);
                }
                return;
            }
            for di in lod_start..lod_end {
                let src = (di * lod_stride).min(ts.len() - 1);
                let v = (ts[src].0 as f64 - epoch) * scale;
                out.push(v as f32);
            }
        }
        AxisSource::Element {
            component,
            element_index,
            ..
        } => {
            let schema = &component.schema;
            convert_element_strided(
                schema,
                node.full_data(),
                *element_index,
                lod_stride,
                lod_start,
                lod_end,
                epoch,
                scale,
                out,
            );
        }
        // List-plot and min/max axes are handled by their own plan
        // paths and never routed through `materialize_axis`; fill with
        // zeros if somehow reached so the GPU buffer stays well-defined.
        AxisSource::LatestSampleIndex { .. }
        | AxisSource::LatestSampleElements { .. }
        | AxisSource::MinMax { .. } => {
            for _ in lod_start..lod_end {
                out.push(0.0);
            }
        }
    }
}

/// Pick the decimation stride for one node.
///
/// Shares the pixel budget proportionally across nodes by length; returns
/// `None` when this node deserves zero samples (skip it entirely).
fn node_stride(node_len: usize, total: usize, pixel_budget: usize) -> Option<usize> {
    if node_len == 0 || total == 0 || pixel_budget == 0 {
        return None;
    }
    let node_budget = ((node_len as f64 / total as f64) * pixel_budget as f64).ceil() as usize;
    if node_budget == 0 {
        return None;
    }
    Some((node_len / node_budget).max(1))
}

/// Primitive types read directly from a mapped byte buffer during
/// decimation. `to_f64` centralises widening.
pub(super) trait PlotValue: zerocopy::FromBytes + Copy + Sized + 'static {
    fn to_f64(self) -> f64;
}

macro_rules! impl_plot_value {
    ($($ty:ty => $conv:expr),* $(,)?) => {
        $(impl PlotValue for $ty {
            #[inline(always)]
            fn to_f64(self) -> f64 { $conv(self) }
        })*
    };
}

impl_plot_value! {
    f64 => |x| x,
    f32 => |x: f32| x as f64,
    i8  => |x: i8| x as f64,
    i16 => |x: i16| x as f64,
    i32 => |x: i32| x as f64,
    i64 => |x: i64| x as f64,
    u8  => |x: u8| x as f64,
    u16 => |x: u16| x as f64,
    u32 => |x: u32| x as f64,
    u64 => |x: u64| x as f64,
}

/// Expand `$body` with `$t` bound to the [`PlotValue`] type matching
/// `$prim`, so byte-buffer readers monomorphize per primitive without
/// repeating the ten-arm match at every call site. `Bool` routes through
/// `u8` — not every byte pattern is a valid `bool`, so `bool` can't
/// implement `FromBytes`.
macro_rules! dispatch_prim {
    ($prim:expr, $t:ident => $body:expr) => {
        match $prim {
            PrimType::F64 => {
                type $t = f64;
                $body
            }
            PrimType::F32 => {
                type $t = f32;
                $body
            }
            PrimType::I64 => {
                type $t = i64;
                $body
            }
            PrimType::I32 => {
                type $t = i32;
                $body
            }
            PrimType::I16 => {
                type $t = i16;
                $body
            }
            PrimType::I8 => {
                type $t = i8;
                $body
            }
            PrimType::U64 => {
                type $t = u64;
                $body
            }
            PrimType::U32 => {
                type $t = u32;
                $body
            }
            PrimType::U16 => {
                type $t = u16;
                $body
            }
            PrimType::U8 | PrimType::Bool => {
                type $t = u8;
                $body
            }
        }
    };
}

/// Decode one element at `sample_index` directly from a raw buffer.
#[inline(always)]
fn read_value<T: PlotValue>(
    data: &[u8],
    sample_index: usize,
    elem_size: usize,
    elem_index: usize,
) -> Option<f64> {
    let offset = sample_index * elem_size + elem_index * size_of::<T>();
    let buf = data.get(offset..offset + size_of::<T>())?;
    T::read_from_bytes(buf).ok().map(|v| v.to_f64())
}

/// Read one element as f64, dispatching on the schema's prim type.
fn read_element_f64(
    schema: &ComponentSchema,
    data: &[u8],
    sample_index: usize,
    element_index: usize,
) -> Option<f64> {
    let elem_size = schema.size();
    if elem_size == 0 {
        return None;
    }
    dispatch_prim!(schema.prim_type, T => {
        read_value::<T>(data, sample_index, elem_size, element_index)
    })
}

/// Materialize every `lod_stride`-th sample of one element into `f32`,
/// applying `(raw - epoch) * scale` per sample.
#[allow(clippy::too_many_arguments)]
fn convert_element_strided(
    schema: &ComponentSchema,
    full_data: &[u8],
    element_index: usize,
    lod_stride: usize,
    from: usize,
    to: usize,
    epoch: f64,
    scale: f64,
    out: &mut Vec<f32>,
) {
    let elem_size = schema.size();
    let max_sample = full_data.len().checked_div(elem_size).unwrap_or(0);
    out.clear();
    out.reserve(to - from);

    #[allow(clippy::too_many_arguments)]
    fn fill<T: PlotValue>(
        data: &[u8],
        lod_stride: usize,
        from: usize,
        to: usize,
        max_sample: usize,
        elem_size: usize,
        elem_index: usize,
        epoch: f64,
        scale: f64,
        out: &mut Vec<f32>,
    ) {
        for decimated_i in from..to {
            let src = (decimated_i * lod_stride).min(max_sample.saturating_sub(1));
            let v = read_value::<T>(data, src, elem_size, elem_index).unwrap_or(0.0);
            out.push(((v - epoch) * scale) as f32);
        }
    }

    dispatch_prim!(schema.prim_type, T => {
        fill::<T>(
            full_data,
            lod_stride,
            from,
            to,
            max_sample,
            elem_size,
            element_index,
            epoch,
            scale,
            out,
        )
    })
}

/// Plan one list-plot trace from the component's latest sample.
///
/// Uses the selected sample bytes, decimates the resulting
/// vector to `pixel_budget`, uploads `(index, value)` pairs and emits a
/// single draw span. Skipped silently when the component has no samples
/// yet — the legend/auto-fit path will simply not see this trace.
#[allow(clippy::too_many_arguments)]
fn plan_list_trace(
    up: &mut Upload<'_>,
    cache: &mut ValueCache,
    upload_x: &mut Vec<f32>,
    upload_y: &mut Vec<f32>,
    x_buf: &wgpu::Buffer,
    y_buf: &wgpu::Buffer,
    component: &Component,
    sample_bytes: &[u8],
    len: usize,
    style: PlotStyle,
    y_epoch: f64,
    y_scale: f64,
    pixel_budget: usize,
) -> TracePlan {
    let mut spans = Vec::new();
    if len == 0 || pixel_budget == 0 {
        return TracePlan { spans };
    }
    let schema = &component.schema;
    let prim_size = schema.prim_type.size();
    if prim_size == 0 || sample_bytes.len() < len * prim_size {
        return TracePlan { spans };
    }

    let stride = node_stride(len, len, pixel_budget).unwrap_or(1);
    let upload_stride = quantize_stride(stride);
    let want = len.div_ceil(upload_stride);
    let available = (VALUE_CAPACITY - cache.cursor) as usize;
    let count = want.min(available);
    if count < want {
        cache.truncated = true;
    }
    let count_u32 = count as u32;
    if count_u32 == 0 {
        return TracePlan { spans };
    }

    // X is the integer index sequence in raw plot space; shift by the
    // frame epoch like any other axis so it matches the view uniform.
    let epoch_x = cache.epoch_x;
    upload_x.clear();
    upload_x.reserve(count);
    for i in 0..count {
        upload_x.push(((i * upload_stride) as f64 - epoch_x) as f32);
    }

    upload_y.clear();
    upload_y.reserve(count);
    convert_latest_sample_strided(
        schema.prim_type,
        sample_bytes,
        len,
        upload_stride,
        prim_size,
        y_epoch,
        y_scale,
        upload_y,
    );

    let byte_offset = cache.cursor as u64 * 4;
    up.write(x_buf, byte_offset, bytemuck::cast_slice(upload_x));
    up.write(y_buf, byte_offset, bytemuck::cast_slice(upload_y));
    let chunk_offset = cache.cursor;
    cache.cursor += count_u32;

    let is_line = matches!(style, PlotStyle::Line);
    let min_for_draw = if is_line { 2u32 } else { 1 };
    if count_u32 >= min_for_draw {
        let instance_end = if is_line {
            chunk_offset + count_u32 - 1
        } else {
            chunk_offset + count_u32
        };
        spans.push(DrawSpan {
            instance_start: chunk_offset,
            instance_end,
        });
    }

    TracePlan { spans }
}

/// Read every `lod_stride`-th element from a single sample's byte buffer
/// into `out` as `f32`. Sibling to [`convert_element_strided`], but the
/// stride moves through *element* offsets within one sample rather than
/// across samples.
#[allow(clippy::too_many_arguments)]
fn convert_latest_sample_strided(
    prim: PrimType,
    sample_bytes: &[u8],
    len: usize,
    lod_stride: usize,
    prim_size: usize,
    epoch: f64,
    scale: f64,
    out: &mut Vec<f32>,
) {
    #[allow(clippy::too_many_arguments)]
    fn fill<T: PlotValue>(
        data: &[u8],
        len: usize,
        lod_stride: usize,
        prim_size: usize,
        epoch: f64,
        scale: f64,
        out: &mut Vec<f32>,
    ) {
        let stride = lod_stride.max(1);
        let mut i = 0;
        while i < len {
            let offset = i * prim_size;
            let v = data
                .get(offset..offset + size_of::<T>())
                .and_then(|b| T::read_from_bytes(b).ok())
                .map(|v| v.to_f64())
                .unwrap_or(0.0);
            out.push(((v - epoch) * scale) as f32);
            i += stride;
        }
    }
    dispatch_prim!(prim, T => {
        fill::<T>(sample_bytes, len, lod_stride, prim_size, epoch, scale, out)
    })
}

#[cfg(test)]
mod tests {
    use super::super::heatmap::{Colormap, EMPTY_INTENSITY, IntensityScale};
    use super::*;
    use metor_db::time_series::{TimeSeries, TimeSeriesNode};
    use metor_proto::types::ComponentId;
    use std::path::Path;

    fn f64_schema() -> ComponentSchema {
        ComponentSchema::new(PrimType::F64, &[1][..])
    }

    #[test]
    fn minmax_selection_keeps_impulses() {
        let schema = f64_schema();
        let n = 32 * 64;
        let mut data = Vec::with_capacity(n * 8);
        for i in 0..n {
            let v = if i % 512 == 100 {
                1000.0
            } else {
                (i as f64 * 0.1).sin()
            };
            data.extend_from_slice(&v.to_le_bytes());
        }
        // stride == MINMAX_BIN_PROBES probes every sample in each bin.
        let stride = MINMAX_BIN_PROBES;
        let mut out = Vec::new();
        select_minmax_indices(&schema, &data, 0, stride, 0, n / stride, &mut out);
        for impulse in [100u32, 612, 1124, 1636] {
            assert!(
                out.contains(&impulse),
                "impulse at {impulse} dropped by decimation"
            );
        }
        assert!(out.len() <= 2 * (n / stride), "selection exceeded budget");
        assert!(out.windows(2).all(|w| w[0] < w[1]), "indices not ascending");
    }

    /// Build a component from nodes written straight to disk — no DB, no
    /// runtime — mirroring a reopened long-running session.
    fn synth_component(
        dir: &Path,
        nodes: usize,
        samples_per_node: usize,
        start_us: i64,
        step_us: i64,
    ) -> Component {
        for n in 0..nodes {
            let node_start = start_us + (n * samples_per_node) as i64 * step_us;
            let (_node, mut writer) =
                TimeSeriesNode::create(dir.join(node_start.to_string()), Timestamp(node_start), 8)
                    .unwrap();
            for i in 0..samples_per_node {
                let ts = node_start + i as i64 * step_us;
                let v = (ts as f64 * 1e-6).sin();
                writer.push(Timestamp(ts), &v.to_le_bytes()).unwrap();
            }
        }
        Component::from_time_series(ComponentId(1), f64_schema(), TimeSeries::open(dir).unwrap())
    }

    /// A frame resolved into an IOSurface holds exactly the pixels the
    /// readback path copies out, and the pool recycles a buffer only once
    /// the frame holding it is gone. 300 px rows exercise both paths' row
    /// padding.
    #[cfg(target_os = "macos")]
    #[test]
    fn surface_frames_match_readback() {
        let Some(mut gpu) = GpuContext::get().map(PlotGpu::new) else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let (w, h) = (300, 100);
        let dir = tempfile::tempdir().unwrap();
        let component = synth_component(dir.path(), 1, 2_000, 0, 1_000);
        let draw = LineDraw {
            x: AxisSource::Timestamps,
            y: AxisSource::Element {
                component: &component,
                element_index: 0,
            },
            y_min: -1.0,
            y_max: 1.0,
            style: PlotStyle::Line,
            color: Hsla::white(),
            stroke_width: 1.5,
            x_clip: None,
            time_clip: None,
        };
        let view = PlotBounds::new(0.0, -1.0, 2.0, 1.0);
        let traces = std::slice::from_ref(&draw);
        let theme = &metor_gpui::DARK;

        let target = RenderTarget::new(&gpu.ctx.device, w, h);
        assert!(gpu.submit(&target, view, 1.0, traces, None, &mut None, theme));
        target
            .staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, |_| {});
        let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
        let expected = read_mapped_bytes(&target.staging, w, h, target.padded_bytes_per_row)
            .expect("staging buffer mapped");
        target.staging.unmap();
        assert!(expected.iter().any(|&b| b != 0), "readback drew nothing");

        let device = gpu.ctx.device.clone();
        let mut pool = super::super::surface::SurfacePool::new(&device, w, h).expect("pool");
        let msaa = msaa_view(&device, w, h);
        let (resolve_view, frame) = pool.acquire(&device).expect("free buffer");
        let dest = Dest {
            width: w,
            height: h,
            msaa_view: &msaa,
            resolve_view,
            readback: None,
        };
        assert!(gpu.submit_into(dest, view, 1.0, traces, None, &mut None, theme));
        gpu.submit_frame();
        let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
        assert!(
            super::super::surface::read_pixels(&frame) == expected,
            "surface pixels differ from readback"
        );

        // `frame` still holds the first buffer, so the next is a new one;
        // once it is dropped the first is free again.
        let (_, second) = pool.acquire(&device).expect("second buffer");
        assert!(!std::ptr::eq(&*second.0, &*frame.0));
        drop(second);
        let first = &*frame.0 as *const _;
        drop(frame);
        let (_, again) = pool.acquire(&device).expect("recycled buffer");
        assert!(std::ptr::eq(&*again.0, first));
    }

    /// Plots recorded into one frame share the uniform and value buffers;
    /// the belt's copies are ordered with the passes, so each plot still
    /// renders exactly what it would alone. Two plots with different data,
    /// views, widths and colors, submitted once, each match a solo render.
    #[test]
    fn batched_plots_match_solo_renders() {
        let Some(mut gpu) = GpuContext::get().map(PlotGpu::new) else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let a = synth_component(dir_a.path(), 1, 3_000, 0, 1_000);
        let b = synth_component(dir_b.path(), 2, 1_500, 500_000, 700);
        let line = |component, color, stroke_width| LineDraw {
            x: AxisSource::Timestamps,
            y: AxisSource::Element {
                component,
                element_index: 0,
            },
            y_min: -1.0,
            y_max: 1.0,
            style: PlotStyle::Line,
            color,
            stroke_width,
            x_clip: None,
            time_clip: None,
        };
        let plots = [
            (
                (300, 100),
                PlotBounds::new(0.0, -1.0, 3_000_000.0, 1.0),
                line(&a, Hsla::white(), 1.0),
            ),
            (
                (200, 160),
                PlotBounds::new(600_000.0, -1.0, 2_400_000.0, 1.0),
                line(&b, Hsla::red(), 2.5),
            ),
        ];
        let theme = &metor_gpui::DARK;
        let read = |gpu: &PlotGpu, t: &RenderTarget| {
            t.staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
            let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
            let bytes = read_mapped_bytes(&t.staging, t.width, t.height, t.padded_bytes_per_row)
                .expect("staging buffer mapped");
            t.staging.unmap();
            bytes
        };

        let solo: Vec<Vec<u8>> = plots
            .iter()
            .map(|((w, h), view, draw)| {
                let t = RenderTarget::new(&gpu.ctx.device, *w, *h);
                assert!(gpu.submit(
                    &t,
                    *view,
                    1.0,
                    std::slice::from_ref(draw),
                    None,
                    &mut None,
                    theme
                ));
                read(&gpu, &t)
            })
            .collect();

        let targets: Vec<RenderTarget> = plots
            .iter()
            .map(|((w, h), _, _)| RenderTarget::new(&gpu.ctx.device, *w, *h))
            .collect();
        for (t, (_, view, draw)) in targets.iter().zip(&plots) {
            let msaa = msaa_view(&gpu.ctx.device, t.width, t.height);
            let dest = Dest {
                width: t.width,
                height: t.height,
                msaa_view: &msaa,
                resolve_view: &t.resolve_view,
                readback: Some(t),
            };
            assert!(gpu.submit_into(
                dest,
                *view,
                1.0,
                std::slice::from_ref(draw),
                None,
                &mut None,
                theme
            ));
        }
        gpu.submit_frame();
        for (i, t) in targets.iter().enumerate() {
            assert!(solo[i].iter().any(|&b| b != 0), "plot {i} drew nothing");
            assert!(read(&gpu, t) == solo[i], "plot {i} differs when batched");
        }
    }

    /// A field-only frame must render: the spectrogram submits no traces at
    /// all, empty cells must stay transparent so the plot background shows
    /// through, and the ramp must actually vary across the value range.
    #[test]
    fn tonemap_colors_covered_cells_and_skips_empty_ones() {
        let Some(mut gpu) = GpuContext::get().map(PlotGpu::new) else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let target = RenderTarget::new(&gpu.ctx.device, 4, 4);
        // Column 0 is uncovered; columns 1..4 hold the values 1, 2, 3.
        let mut grid = vec![EMPTY_INTENSITY; 16];
        for row in 0..4 {
            for col in 1..4 {
                grid[row * 4 + col] = col as f32;
            }
        }
        let draw = IntensityDraw {
            grid: &grid,
            cols: 4,
            rows: 4,
            lo: 1.0,
            hi: 3.0,
            gain: 1.0,
            scale: IntensityScale::Linear,
            colormap: Colormap::Heat,
            trace_color: metor_gpui::DARK.line_colors[0],
            row_view: (0.0, 4.0),
        };
        let mut state = None;
        let drew = gpu.submit(
            &target,
            PlotBounds::new(0.0, 0.0, 1.0, 1.0),
            1.0,
            &[],
            Some(&draw),
            &mut state,
            &metor_gpui::DARK,
        );
        assert!(drew, "a field-only frame submitted nothing");

        target
            .staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, |_| {});
        let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
        let bytes = read_mapped_bytes(&target.staging, 4, 4, target.padded_bytes_per_row)
            .expect("staging buffer mapped");
        target.staging.unmap();

        let pixel = |x: usize, y: usize| {
            let i = (y * 4 + x) * 4;
            [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]
        };
        for y in 0..4 {
            assert_eq!(pixel(0, y)[3], 0, "empty cell painted at row {y}");
            assert_ne!(
                pixel(3, y)[3],
                0,
                "covered cell left transparent at row {y}"
            );
        }
        assert_ne!(
            &pixel(1, 0)[..3],
            &pixel(3, 0)[..3],
            "the ramp's ends resolved to the same color"
        );
    }

    /// Long sessions at realistic microsecond epochs must keep drawing at
    /// every zoom level: uploads stay inside the shared buffers and the
    /// epoch rebase keeps materialized x values small and ordered.
    #[test]
    fn long_range_renders_at_every_zoom() {
        let Some(mut gpu) = GpuContext::get().map(PlotGpu::new) else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let start_us: i64 = 1_700_000_000_000_000;
        let step_us: i64 = 1_000; // 1 kHz
        let samples_per_node = 200_000;
        let nodes = 6;
        let component = synth_component(dir.path(), nodes, samples_per_node, start_us, step_us);
        let end_us = start_us + (nodes * samples_per_node) as i64 * step_us;
        let target = RenderTarget::new(&gpu.ctx.device, 1500, 600);

        let windows = [
            (start_us, end_us),                // full range (~20 min)
            (end_us - 30_000_000, end_us),     // last 30 s
            (end_us - 1_000_000, end_us),      // last 1 s (no decimation)
            (start_us, start_us + 60_000_000), // first minute
        ];
        for (min_x, max_x) in windows {
            let draw = LineDraw {
                x: AxisSource::Timestamps,
                y: AxisSource::Element {
                    component: &component,
                    element_index: 0,
                },
                y_min: -1.0,
                y_max: 1.0,
                style: PlotStyle::Line,
                color: Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 1.0,
                    a: 1.0,
                },
                stroke_width: 1.0,
                x_clip: None,
                time_clip: None,
            };
            let view = PlotBounds::new(min_x as f64, 0.0, max_x as f64, 1.0);
            let drew = gpu.submit(
                &target,
                view,
                1.0,
                std::slice::from_ref(&draw),
                None,
                &mut None,
                &metor_gpui::DARK,
            );
            let span_secs = (max_x - min_x) as f64 * 1e-6;
            assert!(drew, "no spans drawn for window of {span_secs}s");
            assert!(
                !gpu.cache.truncated,
                "decimated upload should fit capacity for window of {span_secs}s"
            );
            assert!(gpu.cache.cursor <= VALUE_CAPACITY);
            // Epoch rebase: the last uploaded chunk's x values are small
            // window-relative seconds, ordered, and finite.
            assert!(!gpu.upload_x.is_empty());
            assert!(
                gpu.upload_x.iter().all(|x| x.is_finite()
                    && *x >= -span_secs as f32
                    && *x <= 2.0 * span_secs as f32),
                "x values escaped the rebased window for {span_secs}s"
            );
            assert!(
                gpu.upload_x.windows(2).all(|w| w[0] <= w[1]),
                "x values out of order for {span_secs}s"
            );
            // Edge coverage: the newest chunk (uploaded last) must reach the
            // window's right boundary — decimation is required to anchor the
            // boundary sample so lines run to the plot edge rather than
            // stopping a bin short.
            let last_x = *gpu.upload_x.last().unwrap() as f64;
            assert!(
                last_x >= span_secs - step_us as f64 * 1e-6 - 1e-6,
                "right edge uncovered for {span_secs}s: last x {last_x}"
            );
        }
    }

    fn view(x: (f64, f64), axes: &[(f64, f64)]) -> PlotView {
        PlotView {
            x,
            axes: axes.iter().copied().collect(),
        }
    }

    /// A frame drawn at one view lands under the next: a pan slides it by
    /// whole device pixels, a zoom scales it about the zoom point, and a
    /// drag on one of several axes leaves it vertically where it was.
    #[test]
    fn a_frame_follows_the_view_it_trails() {
        use gpui::{point, px, size};
        let bounds = Bounds::new(point(px(10.0), px(20.0)), size(px(400.0), px(200.0)));
        let drawn = view((0.0, 100.0), &[(0.0, 10.0), (-1.0, 1.0)]);
        assert_eq!(placed(bounds, 2.0, &drawn, &drawn), bounds);

        // Dragging right 30.3 px and down 12 px: the data moves with the
        // pointer, rounded to the device grid.
        let panned = drawn
            .clone()
            .offset_x(-30.3 / 400.0)
            .offset_y_all(12.0 / 200.0);
        let at = placed(bounds, 2.0, &drawn, &panned);
        assert_eq!(at.size, bounds.size);
        assert_eq!(at.origin, point(px(40.5), px(32.0)));

        // A 2x zoom about the middle doubles it about the middle.
        let zoomed = drawn.clone().zoom_x(0.5, 0.5).zoom_y_all(0.5, 0.5);
        let at = placed(bounds, 2.0, &drawn, &zoomed);
        assert_eq!(at.size, size(px(800.0), px(400.0)));
        assert_eq!(at.origin, point(px(-190.0), px(-80.0)));

        // One axis of two dragged: X still follows, Y holds.
        let one_axis = drawn.clone().offset_x(0.25).offset_axis_y(1, 0.1);
        let at = placed(bounds, 2.0, &drawn, &one_axis);
        assert_eq!(at.origin, point(px(-90.0), px(20.0)));
        assert_eq!(at.size, bounds.size);

        // A degenerate view can't be mapped; the frame stays put.
        let flat = view((5.0, 5.0), &[(0.0, 10.0), (-1.0, 1.0)]);
        assert_eq!(placed(bounds, 2.0, &drawn, &flat), bounds);
    }

    /// Readback is asynchronous, so while a drag requests the frame for
    /// each new view, the one on hand was drawn at the previous view. Paint
    /// must place it under the new one, or the lines trail the pointer (and
    /// the axes) by a frame's worth of pan. Bounded: 2 000 samples, a
    /// 500x300 target, ten frames.
    #[gpui::test]
    fn a_drag_paints_the_last_frame_under_the_new_view(cx: &mut gpui::TestAppContext) {
        use gpui::{point, px, size};
        if crate::gpu_context::GpuContext::get().is_none() {
            eprintln!("skipping: no GPU available");
            return;
        }
        let deadline = web_time::Instant::now() + std::time::Duration::from_secs(30);
        cx.update(|cx| metor_gpui::set_theme(cx, Arc::new(metor_gpui::DARK.clone())));
        let dir = tempfile::tempdir().unwrap();
        let component = synth_component(dir.path(), 1, 2_000, 0, 1_000);
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(500.0), px(300.0)));
        let draw = LineDraw {
            x: AxisSource::Timestamps,
            y: AxisSource::Element {
                component: &component,
                element_index: 0,
            },
            y_min: -1.0,
            y_max: 1.0,
            style: PlotStyle::Line,
            color: Hsla::white(),
            stroke_width: 1.0,
            x_clip: None,
            time_clip: None,
        };
        let start = view((0.0, 1_000_000.0), &[(-1.0, 1.0)]);
        let mut state = PlotRenderState::default();
        // 8 px of drag per frame; each frame lands only after it is painted.
        let mut trailed = 0;
        let mut drawn = start.clone();
        for f in 0..=10 {
            assert!(web_time::Instant::now() < deadline, "drag test timed out");
            let current = start.clone().offset_x(-8.0 / 500.0 * f as f64);
            let handle = cx
                .update(|cx| {
                    state.render_placed(
                        cx,
                        bounds,
                        1.0,
                        current.x_bounds(),
                        current.clone(),
                        std::slice::from_ref(&draw),
                        None,
                    )
                })
                .expect("frame submitted");
            cx.update(PlotRenderState::flush);
            if f > 0 {
                // This frame paints the last render, drawn at `drawn`.
                let at = state.placement(bounds, 1.0);
                trailed += usize::from(drawn.bits() != current.bits());
                let want = (drawn.x.0 - current.x.0) / (current.x.1 - current.x.0) * 500.0;
                let off = f64::from(f32::from(at.origin.x)) - want;
                assert!(off.abs() <= 0.5, "frame {f} painted {off} px off the view");
                assert_eq!(at.size, bounds.size);
            }
            let frame = handle.finish().expect("frame");
            state.set_frame(frame, current.clone(), false);
            drawn = current;
        }
        assert_eq!(trailed, 10, "every drag frame paints the previous render");
    }

    /// Per-frame cost of a drag over a fullscreen retina plot: plan and
    /// submit, then the readback a frame waits on before it can paint.
    /// `cargo test --release -p metor-panel pan_frame_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "timing, needs a GPU"]
    fn pan_frame_cost() {
        let Some(mut gpu) = GpuContext::get().map(PlotGpu::new) else {
            eprintln!("skipping: no GPU available");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let start_us: i64 = 1_700_000_000_000_000;
        let step_us: i64 = 1_000;
        let component = synth_component(dir.path(), 6, 200_000, start_us, step_us);
        for (w, h) in [(1500, 600), (3000, 1700)] {
            let target = RenderTarget::new(&gpu.ctx.device, w, h);
            // Stands in for gpui's atlas upload of each read-back frame.
            let upload_tex = gpu.ctx.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("atlas stand-in"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            #[cfg(target_os = "macos")]
            let device = gpu.ctx.device.clone();
            #[cfg(target_os = "macos")]
            let (mut pool, surface_msaa) = (
                super::super::surface::SurfacePool::new(&device, w, h).unwrap(),
                msaa_view(&device, w, h),
            );
            let span = 60_000_000_i64;
            let (mut submit, mut readback, mut image, mut upload) = (0.0, 0.0, 0.0, 0.0);
            #[cfg(target_os = "macos")]
            let mut surface = 0.0;
            let frames = 60;
            for f in 0..frames {
                let min_x = start_us + 100_000_000 + f * 100_000;
                let draw = LineDraw {
                    x: AxisSource::Timestamps,
                    y: AxisSource::Element {
                        component: &component,
                        element_index: 0,
                    },
                    y_min: -1.0,
                    y_max: 1.0,
                    style: PlotStyle::Line,
                    color: Hsla::white(),
                    stroke_width: 1.0,
                    x_clip: None,
                    time_clip: None,
                };
                let view = PlotBounds::new(min_x as f64, 0.0, (min_x + span) as f64, 1.0);
                let t0 = web_time::Instant::now();
                assert!(gpu.submit(
                    &target,
                    view,
                    2.0,
                    std::slice::from_ref(&draw),
                    None,
                    &mut None,
                    &metor_gpui::DARK,
                ));
                target
                    .staging
                    .slice(..)
                    .map_async(wgpu::MapMode::Read, |_| {});
                let t1 = web_time::Instant::now();
                let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
                let bytes =
                    read_mapped_bytes(&target.staging, w, h, target.padded_bytes_per_row).unwrap();
                target.staging.unmap();
                let t2 = web_time::Instant::now();
                let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(w, h, bytes).unwrap();
                let t3 = web_time::Instant::now();
                gpu.ctx.queue.write_texture(
                    upload_tex.as_image_copy(),
                    buffer.as_raw(),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w * 4),
                        rows_per_image: Some(h),
                    },
                    upload_tex.size(),
                );
                gpu.ctx.queue.submit(None);
                let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
                let t4 = web_time::Instant::now();
                let _img =
                    RenderImage::new(SmallVec::<[Frame; 1]>::from_elem(Frame::new(buffer), 1));
                submit += (t1 - t0).as_secs_f64();
                readback += (t2 - t1).as_secs_f64();
                image += (t3 - t2).as_secs_f64();
                upload += (t4 - t3).as_secs_f64();

                // The same frame on the surface path: submit, wait, done.
                #[cfg(target_os = "macos")]
                {
                    let t0 = web_time::Instant::now();
                    let (resolve_view, frame) = pool.acquire(&device).unwrap();
                    assert!(gpu.submit_into(
                        Dest {
                            width: w,
                            height: h,
                            msaa_view: &surface_msaa,
                            resolve_view,
                            readback: None,
                        },
                        view,
                        2.0,
                        std::slice::from_ref(&draw),
                        None,
                        &mut None,
                        &metor_gpui::DARK,
                    ));
                    gpu.submit_frame();
                    let _ = gpu.ctx.device.poll(wgpu::PollType::wait_indefinitely());
                    drop(frame);
                    surface += t0.elapsed().as_secs_f64();
                }
            }
            let ms = |s: f64| s * 1e3 / frames as f64;
            eprintln!(
                "{w}x{h} readback: submit {:.2} + gpu+readback {:.2} + image {:.2} + atlas upload {:.2} = {:.2} ms per frame",
                ms(submit),
                ms(readback),
                ms(image),
                ms(upload),
                ms(submit + readback + image + upload),
            );
            #[cfg(target_os = "macos")]
            eprintln!(
                "{w}x{h} surface: submit+gpu {:.2} ms per frame",
                ms(surface)
            );
        }
    }
}
