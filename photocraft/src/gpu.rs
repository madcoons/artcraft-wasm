//! Draws documents to a canvas with WebGPU: photocraft-gpu composites, a blit puts its chunks on
//! the canvas.

use photocraft_doc::Document;
use photocraft_gpu::{Compositor, DeviceHealth};
use wasm_bindgen::prelude::*;
use web_sys::OffscreenCanvas;

use crate::err;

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

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    blit: wgpu::RenderPipeline,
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

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(BLIT.into()) });
        let blit = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[Some(config.format.into())] }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        Ok(Gpu { device, queue, surface, config, blit, health, compositor })
    }

    /// Composites `doc` to the canvas, or clears it without one.
    pub fn draw(&mut self, doc: Option<&Document>) -> Result<(), JsValue> {
        // Other faults (out of memory, a rejected command) leave a working device: the compositor
        // then refuses every document, and they are drawn from the CPU composite below.
        if let Some(fault) = self.health.fault().filter(|f| f.is_lost()) {
            return Err(lost(&fault.to_string()));
        }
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
        let composited = compositor.render(device, queue, doc, bounds, |encoder, chunk| {
            let r = chunk.rect;
            pass(encoder, std::mem::take(&mut first), Some((chunk.view, [(r.x0 - bounds.x0) as u32, (r.y0 - bounds.y0) as u32, r.width(), r.height()])));
        });
        if composited.is_err() {
            let image = photocraft_compose::flatten(doc).to_rgba8();
            let size = wgpu::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 };
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            queue.write_texture(texture.as_image_copy(), &image.pixels, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * image.width), rows_per_image: None }, size);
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
