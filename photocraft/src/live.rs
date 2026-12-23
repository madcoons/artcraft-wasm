//! Live smart objects: a canvas another engine draws to, placed where a smart object's contents go
//! and handed to the compositor as that layer's texture.

use photocraft_algo::transform::Homography;
use photocraft_algo::warp::place_source_projective_sampled;
use photocraft_doc::{DocId, Document, Layer, LayerContent};
use photocraft_engine::smart_cmds;
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use wasm_bindgen::prelude::*;
use web_sys::OffscreenCanvas;

/// The canvas set for a smart object, and the document it's in.
pub struct Source {
    pub doc: DocId,
    pub canvas: OffscreenCanvas,
}

/// Where a smart object's contents land.
pub struct Place {
    /// The part of the document they cover, inside the canvas.
    pub rect: Rect,
    /// Takes a pixel of `rect` to the contents, whose corners are (0, 0) and (1, 1): the rows of a
    /// matrix, whose third component is positive in front of the horizon.
    pub to_unit: [[f32; 4]; 3],
    /// The contents' outline, opaque: stands in for the layer's pixels, which tell the compositor
    /// where the layer draws and what shape its effects follow.
    pub outline: Surface,
}

/// Larger outlines (in pixels, on and off the canvas) could run out of wasm memory.
const MAX_OUTLINE: f64 = (1 << 28) as f64;

/// Where the contents of `layer` land, or why they can't be live.
pub fn place(doc: &Document, layer: &Layer) -> Result<Place, String> {
    let LayerContent::Smart(smart) = &layer.content else { return Err("the layer is not a smart object".into()) };
    if smart.filters_enabled && smart.smart_filters.iter().any(|f| f.visible) {
        return Err("smart filters can't be applied to a live source: turn them off first".into());
    }
    let (source, quad) = smart_cmds::placed_box(doc, layer)
        .ok_or("the smart object can't be live: it is warped, in a frame, or its contents can't be read")?;
    let [x0, y0, x1, y1] = source;
    let extent = |axis: usize| {
        let values = quad.map(|corner| corner[axis]);
        values.into_iter().fold(f64::MIN, f64::max) - values.into_iter().fold(f64::MAX, f64::min)
    };
    if extent(0) * extent(1) > MAX_OUTLINE {
        return Err("the smart object is placed too large to be live".into());
    }

    let placement = smart_cmds::placement(smart);
    let mut format = doc.pixel_format();
    format.alpha = true;
    let source_rect = Rect::new(x0 as i32, y0 as i32, x1 as i32, y1 as i32);
    let mut opaque = Surface::new(format);
    opaque.fill_rect(source_rect, &vec![1.; format.channels()]);
    let outline = place_source_projective_sampled(&opaque, source_rect, &placement, None, smart.sampling()).map_err(|e| e.to_string())?;
    let rect = outline.content_bounds().intersect(&doc.bounds());

    let inverse = placement.inverse().ok_or("the smart object is flattened to a line")?;
    let to_unit = Homography([1. / (x1 - x0), 0., -x0 / (x1 - x0), 0., 1. / (y1 - y0), -y0 / (y1 - y0), 0., 0., 1.]);
    let from_rect = Homography([1., 0., rect.x0.into(), 0., 1., rect.y0.into(), 0., 0., 1.]);
    let m = to_unit.mul(&inverse).mul(&from_rect).0;
    let side = placement.front_side(source);
    let row = |i: usize| [(m[i] * side) as f32, (m[i + 1] * side) as f32, (m[i + 2] * side) as f32, 0.];
    Ok(Place { rect, to_unit: [row(0), row(3), row(6)], outline })
}

/// Fails with the browser's error when `canvas` can't be copied to a texture: it has no context
/// yet, or shows another site's image. wgpu panics on it, so ask with one pixel first.
pub fn check_copy(device: &wgpu::Device, queue: &wgpu::Queue, canvas: &OffscreenCanvas) -> Result<(), JsValue> {
    let (Some(device), Some(queue)) = (device.as_webgpu(), queue.as_webgpu()) else { return Ok(()) };
    let get = |object: &JsValue, key: &str| js_sys::Reflect::get(object, &key.into());
    let object = |json: &str| js_sys::JSON::parse(json);
    let (device, queue): (&JsValue, &JsValue) = (device.as_ref(), queue.as_ref());
    // Usage: COPY_DST | RENDER_ATTACHMENT, which the copy needs.
    let texture = get(device, "createTexture")?.unchecked_into::<js_sys::Function>().call1(device, &object(r#"{"size":[1,1],"format":"rgba8unorm","usage":18}"#)?)?;
    let (from, to) = (js_sys::Object::new(), js_sys::Object::new());
    js_sys::Reflect::set(&from, &"source".into(), canvas)?;
    js_sys::Reflect::set(&to, &"texture".into(), &texture)?;
    let copied = get(queue, "copyExternalImageToTexture")?.unchecked_into::<js_sys::Function>().call3(queue, &from, &to, &object("[1,1]")?);
    get(&texture, "destroy")?.unchecked_into::<js_sys::Function>().call0(&texture)?;
    copied.map(|_| ())
}
