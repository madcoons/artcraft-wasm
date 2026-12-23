//! Draws documents to a canvas with WebGPU: photocraft-gpu composites, a blit puts its chunks on
//! the canvas.

use std::collections::HashMap;

use photocraft_doc::{Document, LayerContent, LayerId};
use photocraft_geom::Rect;
use photocraft_gpu::{Compositor, DeviceHealth};
use wasm_bindgen::prelude::*;
use web_sys::OffscreenCanvas;

use crate::err;
use crate::live::{self, Place, Source};

/// A triangle over the viewport, showing a straight-alpha texture whose top left texel goes to the
/// canvas position packed in the instance index (x low, y high 16 bits). The canvas is premultiplied.
const BLIT: &str = "
struct Vertex { @builtin(position) position: vec4f, @location(0) @interpolate(flat, either) origin: vec2i }
@group(0) @binding(0) var image: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32, @builtin(instance_index) origin: u32) -> Vertex {
  let corner = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
  return Vertex(vec4f(corner * 2. - 1., 0., 1.), vec2i(i32(origin & 0xffffu), i32(origin >> 16u)));
}
@fragment fn fs(v: Vertex) -> @location(0) vec4f {
  let c = textureLoad(image, vec2i(v.position.xy) - v.origin, 0);
  return vec4f(c.rgb * c.a, c.a);
}";

/// Draws a live source's canvas (`image`, premultiplied) into the texture of its smart object's rect,
/// straight-alpha, with antialiased edges.
// shortcut: one bilinear sample, so a canvas over twice the size it's placed at shimmers; build
// mipmaps once a caller can't size its canvas to fit.
const PLACE: &str = "
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var smooth_: sampler;
@group(0) @binding(2) var<uniform> to_unit: array<vec4f, 3>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
  return vec4f(vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2. - 1., 0., 1.);
}
@fragment fn fs(@builtin(position) position: vec4f) -> @location(0) vec4f {
  let p = vec3f(position.xy, 1.);
  let q = vec3f(dot(to_unit[0].xyz, p), dot(to_unit[1].xyz, p), dot(to_unit[2].xyz, p));
  let uv = q.xy / q.z;
  // How far uv moves per pixel, so the distance to an edge comes out in pixels.
  let dx = (vec2f(to_unit[0].x, to_unit[1].x) - uv * to_unit[2].x) / q.z;
  let dy = (vec2f(to_unit[0].y, to_unit[1].y) - uv * to_unit[2].y) / q.z;
  let edge = clamp(min(uv, 1. - uv) / sqrt(dx * dx + dy * dy) + .5, vec2f(0.), vec2f(1.));
  let c = textureSampleLevel(image, smooth_, uv, 0.);
  if (q.z <= 0. || c.a <= 0.) { return vec4f(0.); }
  return vec4f(c.rgb / c.a, c.a * edge.x * edge.y);
}";

/// A live source's textures, kept while its smart object stays as it is.
struct Placed {
    /// What the rest was made from.
    content: LayerContent,
    bounds: Rect,
    place: Place,
    to_unit: wgpu::Buffer,
    /// A copy of the canvas, at its size.
    image: wgpu::Texture,
    /// What the compositor draws, over `place.rect`.
    layer: wgpu::Texture,
}

impl Drop for Placed {
    /// Dropping a texture only leaves it to the JS garbage collector.
    fn drop(&mut self) {
        self.image.destroy();
        self.layer.destroy();
        self.to_unit.destroy();
    }
}

fn rgba8(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    blit: wgpu::RenderPipeline,
    place: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    placed: HashMap<LayerId, Placed>,
    /// Frames drawn with live sources.
    live_frame: u64,
    health: DeviceHealth,
    /// Caches layer textures between draws.
    pub compositor: Compositor,
}

impl Gpu {
    /// Everything that can fail comes before the canvas gets its context: a canvas can't change
    /// context type, and the caller falls back to a 2D one.
    pub async fn create(canvas: &OffscreenCanvas) -> Result<Gpu, JsError> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::BROWSER_WEBGPU;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = instance.request_adapter(&Default::default()).await.map_err(err)?;
        // The default limits stop at 8192 pixels a side, whatever the GPU can do.
        let limits = adapter.limits();
        let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor { required_limits: limits, ..Default::default() }).await.map_err(err)?;
        let health = DeviceHealth::watch(&device);
        let mut compositor = Compositor::try_new_with_format(&device, Compositor::preferred_acc_format(&adapter)).map_err(|e| err(e.0))?;
        compositor.set_health(health.clone());

        let surface = instance.create_surface(wgpu::SurfaceTarget::OffscreenCanvas(canvas.clone())).map_err(err)?;
        let mut config = surface.get_default_config(&adapter, canvas.width().max(1), canvas.height().max(1)).ok_or_else(|| err("the canvas can't be used with this GPU"))?;
        // The composite is sRGB-encoded already.
        config.format = config.format.remove_srgb_suffix();
        config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        surface.configure(&device, &config);

        let pipeline = |source: &'static str, format: wgpu::TextureFormat| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(source.into()) });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: None,
                vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(format.into())] }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let blit = pipeline(BLIT, config.format);
        let place = pipeline(PLACE, wgpu::TextureFormat::Rgba8Unorm);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        Ok(Gpu { device, queue, surface, config, blit, place, sampler, placed: HashMap::new(), live_frame: 0, health, compositor })
    }

    /// Frees the textures of live sources `keep` rejects.
    pub fn retain_live(&mut self, keep: impl Fn(LayerId) -> bool) {
        self.placed.retain(|id, _| keep(*id));
    }

    /// Copies each live source of `doc` into its smart object's texture and gives those to the
    /// compositor. Returns the document to composite in place of `doc`, if it has any.
    fn sync_live(&mut self, doc: &Document, live: &HashMap<LayerId, Source>) -> Result<Option<Document>, JsValue> {
        let mut external = Vec::new();
        let mut drawn = None;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (&id, source) in live.iter().filter(|(_, s)| s.doc == doc.id) {
            // Edited since into something that can't be live: it shows its own pixels.
            let Some(layer) = doc.layer(id) else { continue };
            if !self.placed.get(&id).is_some_and(|p| p.content == layer.content && p.bounds == doc.bounds()) {
                self.placed.remove(&id);
                let Ok(place) = live::place(doc, layer) else { continue };
                let bytes: Vec<u8> = place.to_unit.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
                let to_unit = self.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: bytes.len() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
                self.queue.write_buffer(&to_unit, 0, &bytes);
                let image = rgba8(&self.device, 1, 1);
                let texture = rgba8(&self.device, place.rect.width().max(1), place.rect.height().max(1));
                self.placed.insert(id, Placed { content: layer.content.clone(), bounds: doc.bounds(), place, to_unit, image, layer: texture });
            }
            let Some(placed) = self.placed.get_mut(&id) else { continue };
            if placed.place.rect.is_empty() {
                continue;
            }

            let (width, height) = (source.canvas.width(), source.canvas.height());
            let max = self.device.limits().max_texture_dimension_2d;
            if width == 0 || height == 0 || width.max(height) > max {
                return Err(err(format!("a live source is {width}x{height}; it must be 1 to {max} pixels a side")).into());
            }
            live::check_copy(&self.device, &self.queue, &source.canvas)?;
            if (placed.image.width(), placed.image.height()) != (width, height) {
                placed.image.destroy();
                placed.image = rgba8(&self.device, width, height);
            }
            self.queue.copy_external_image_to_texture(
                &wgpu::CopyExternalImageSourceInfo { source: wgpu::ExternalImageSource::OffscreenCanvas(source.canvas.clone()), origin: wgpu::Origin2d::ZERO, flip_y: false },
                wgpu::CopyExternalImageDestInfo {
                    texture: &placed.image,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                    color_space: wgpu::PredefinedColorSpace::Srgb,
                    premultiplied_alpha: true,
                },
                placed.image.size(),
            );

            let view = placed.layer.create_view(&Default::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.place.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&placed.image.create_view(&Default::default())) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: placed.to_unit.as_entire_binding() },
                ],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.place);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);

            if let Some(layer) = drawn.get_or_insert_with(|| doc.clone()).layer_mut(id) {
                if let LayerContent::Smart(smart) = &mut layer.content {
                    smart.cache = Some(placed.place.outline.clone());
                }
                // The compositor reuses what it drew below and above a layer until the layer
                // changes; the name changes nothing else.
                self.live_frame += 1;
                layer.name = format!("live {}", self.live_frame).into();
            }
            external.push((id, (view, placed.place.rect)));
        }
        self.queue.submit([encoder.finish()]);
        self.compositor.set_external_layers(external);
        Ok(drawn)
    }

    /// Composites `doc` to the canvas, with `live` in place of its smart objects' contents, or
    /// clears it without a document.
    pub fn draw(&mut self, doc: Option<&Document>, live: &HashMap<LayerId, Source>) -> Result<(), JsValue> {
        // Other faults (out of memory, a rejected command) leave a working device: the compositor
        // then refuses every document, and they are drawn from the CPU composite below.
        if let Some(fault) = self.health.fault().filter(|f| f.is_lost()) {
            return Err(lost(&fault.to_string()));
        }
        let with_live = match doc {
            Some(doc) => self.sync_live(doc, live)?,
            None => None,
        };
        let Gpu { device, queue, surface, config, blit, compositor, .. } = self;
        if let Some(b) = doc.map(Document::bounds)
            && (config.width, config.height) != (b.width(), b.height())
        {
            let max = device.limits().max_texture_dimension_2d;
            if b.width().max(b.height()) > max {
                return Err(err(format!("the document is {}x{}, larger than the {max} pixels a side this GPU can draw", b.width(), b.height())).into());
            }
            (config.width, config.height) = (b.width(), b.height());
            surface.configure(device, config);
        }
        let (wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame)) = surface.get_current_texture() else {
            return Err(lost("the canvas gave no texture to draw to"));
        };
        let target = frame.texture.create_view(&Default::default());

        // `image` is what to blit and its rect on the canvas; the first pass of a frame clears it.
        let pass = |encoder: &mut wgpu::CommandEncoder, clear: bool, image: Option<(&wgpu::TextureView, [u32; 4])>| {
            let load = if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            let Some((view, [x, y, width, height])) = image else { return };
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &blit.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }],
            });
            pass.set_pipeline(blit);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.set_viewport(x as f32, y as f32, width as f32, height as f32, 0., 1.);
            let origin = x | y << 16;
            pass.draw(0..3, origin..origin + 1);
        };

        let Some(doc) = doc else {
            let mut encoder = device.create_command_encoder(&Default::default());
            pass(&mut encoder, true, None);
            queue.submit([encoder.finish()]);
            queue.present(frame);
            return Ok(());
        };

        let bounds = doc.bounds();
        let mut first = true;
        let composited = compositor.render(device, queue, with_live.as_ref().unwrap_or(doc), bounds, |encoder, chunk| {
            let r = chunk.rect;
            pass(encoder, std::mem::take(&mut first), Some((chunk.view, [(r.x0 - bounds.x0) as u32, (r.y0 - bounds.y0) as u32, r.width(), r.height()])));
        });
        if composited.is_err() {
            let image = photocraft_compose::flatten(doc).to_rgba8();
            let texture = rgba8(device, image.width, image.height);
            queue.write_texture(texture.as_image_copy(), &image.pixels, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * image.width), rows_per_image: None }, texture.size());
            let mut encoder = device.create_command_encoder(&Default::default());
            pass(&mut encoder, true, Some((&texture.create_view(&Default::default()), [0, 0, image.width, image.height])));
            queue.submit([encoder.finish()]);
            // Dropping a texture only leaves it to the JS garbage collector.
            texture.destroy();
        }
        queue.present(frame);
        Ok(())
    }
}

impl Drop for Gpu {
    /// Frees every texture now; dropping them only leaves them to the JS garbage collector.
    fn drop(&mut self) {
        self.device.destroy();
    }
}

/// The error a host recognises by its `name`, to call `restore`.
fn lost(message: &str) -> JsValue {
    let error = js_sys::Error::new(message);
    error.set_name("DeviceLostError");
    error.into()
}
