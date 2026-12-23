//! A PhotoCraft session in the browser: open a file from its bytes, run any engine
//! command by id, and draw the active document to a canvas.

mod gpu;
mod live;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpu::Gpu;
use live::Source;
use photocraft_doc::{Document, LayerId};
use photocraft_engine::{Session, file_cmds};
use wasm_bindgen::prelude::*;
use web_sys::{ImageData, OffscreenCanvas, OffscreenCanvasRenderingContext2d};

fn err(e: impl std::fmt::Display) -> JsError {
    JsError::new(&e.to_string())
}

enum Renderer {
    Gpu(Gpu),
    Cpu(OffscreenCanvasRenderingContext2d),
}

/// A PhotoCraft session that draws to its own canvas. Make one with `Editor.create(canvas)`.
#[wasm_bindgen]
pub struct Editor {
    session: Session,
    canvas: OffscreenCanvas,
    /// The canvases drawn in place of smart objects' contents.
    live: HashMap<LayerId, Source>,
    /// Shared with a running `restore`, which must not borrow the editor while it waits.
    renderer: Rc<RefCell<Renderer>>,
}

#[wasm_bindgen]
impl Editor {
    /// Makes an editor that draws to `canvas`, with WebGPU when the browser gives a device and on
    /// the CPU otherwise. The canvas must not have a context yet, and belongs to the editor from
    /// now on: `draw` also sets its size.
    pub async fn create(canvas: OffscreenCanvas) -> Result<Editor, JsError> {
        let renderer = match Gpu::create(&canvas).await {
            Ok(gpu) => Renderer::Gpu(gpu),
            Err(_) => {
                let context = canvas.get_context("2d").ok().flatten();
                Renderer::Cpu(context.ok_or_else(|| err("the canvas already has another context"))?.unchecked_into())
            }
        };
        Ok(Editor { session: Session::new(), canvas, live: HashMap::new(), renderer: Rc::new(RefCell::new(renderer)) })
    }

    /// What draws to the canvas. Set by `create`; it never changes.
    #[wasm_bindgen(getter, unchecked_return_type = "\"webgpu\" | \"cpu\"")]
    pub fn renderer(&self) -> String {
        match *self.renderer.borrow() {
            Renderer::Gpu(_) => "webgpu".into(),
            Renderer::Cpu(_) => "cpu".into(),
        }
    }

    /// Opens a file and makes it the active document. It's decoded by `name`'s extension, or by
    /// `ext` when given. Returns `{ document, color, warnings }`.
    #[wasm_bindgen(js_name = openBytesAs)]
    pub fn open_bytes_as(&mut self, name: &str, bytes: &[u8], ext: Option<String>) -> Result<JsValue, JsError> {
        let opened = file_cmds::open_bytes_as(&mut self.session, name, bytes, ext.as_deref(), None);
        self.release_closed();
        to_js(&opened.map_err(err)?)
    }

    /// Runs an engine command by id, e.g. `execute("image.imageSize", { width: 1600 })`.
    pub fn execute(&mut self, id: &str, params: JsValue) -> Result<JsValue, JsError> {
        let params = if params.is_undefined() { "{}".into() } else { String::from(js_sys::JSON::stringify(&params).map_err(|_| err("params are not JSON"))?) };
        let result = self.session.execute(id, serde_json::from_str(&params)?);
        self.release_closed();
        to_js(&result.map_err(err)?)
    }

    /// Draws `canvas` in place of the contents of smart object `layer` (an id from
    /// `document.inspect`) of the active document, or its own contents again without one. The
    /// canvas is stretched to the contents' box, and every `draw` takes the frame it then shows.
    ///
    /// Throws when `renderer` is `"cpu"`, and when the smart object is warped, in a frame or has
    /// visible smart filters.
    #[wasm_bindgen(js_name = setLiveSource)]
    pub fn set_live_source(&mut self, layer: f64, canvas: Option<OffscreenCanvas>) -> Result<(), JsError> {
        let id = LayerId(layer as u64);
        let Some(canvas) = canvas else {
            self.live.remove(&id);
            self.release_closed();
            return Ok(());
        };
        if matches!(*self.renderer.borrow(), Renderer::Cpu(_)) {
            return Err(err("live sources need WebGPU"));
        }
        let doc = &self.session.active().ok_or_else(|| err("no document"))?.doc;
        live::place(doc, doc.layer(id).ok_or_else(|| err(format!("no layer {layer}")))?).map_err(err)?;
        self.live.insert(id, Source { doc: doc.id, canvas });
        Ok(())
    }

    /// Composites the active document to the canvas and sizes the canvas to it. Clears the canvas
    /// when no document is open.
    ///
    /// Throws an error whose `name` is `"DeviceLostError"` when the GPU device is lost: await
    /// `restore()`, then draw again.
    // shortcut: values go out unconverted, right for sRGB documents only; CMYK or other profiles
    // need photocraft_engine::display_color, once a caller has such documents.
    pub fn draw(&mut self) -> Result<(), JsValue> {
        let doc = self.session.active().map(|d| &*d.doc);
        match &mut *self.renderer.borrow_mut() {
            Renderer::Gpu(gpu) => gpu.draw(doc, &self.live),
            Renderer::Cpu(context) => {
                let Some(doc) = doc else {
                    context.clear_rect(0., 0., self.canvas.width().into(), self.canvas.height().into());
                    return Ok(());
                };
                let image = composite(doc)?;
                // Setting a size, even the same one, reallocates the canvas.
                if (self.canvas.width(), self.canvas.height()) != (image.width(), image.height()) {
                    self.canvas.set_width(image.width());
                    self.canvas.set_height(image.height());
                }
                context.put_image_data(&image, 0., 0.)
            }
        }
    }

    /// Composites the active document on the CPU and returns a copy of its pixels, straight
    /// (not premultiplied) RGBA8. Doesn't touch the canvas. Throws when no document is open.
    #[wasm_bindgen(js_name = readPixels)]
    pub fn read_pixels(&self) -> Result<ImageData, JsValue> {
        composite(&self.session.active().ok_or_else(|| err("no document"))?.doc)
    }

    /// Gets a new GPU device for the same canvas after `draw` threw a `"DeviceLostError"`. Open
    /// documents are kept; call `draw()` afterwards. Rejects when the browser gives no device, and
    /// can then be called again. Does nothing when `renderer` is `"cpu"`.
    #[wasm_bindgen(unchecked_return_type = "Promise<void>")]
    pub fn restore(&self) -> js_sys::Promise {
        let (canvas, renderer) = (self.canvas.clone(), self.renderer.clone());
        wasm_bindgen_futures::future_to_promise(async move {
            if matches!(*renderer.borrow(), Renderer::Gpu(_)) {
                let gpu = Gpu::create(&canvas).await?;
                *renderer.borrow_mut() = Renderer::Gpu(gpu);
            }
            Ok(JsValue::UNDEFINED)
        })
    }
}

impl Editor {
    /// Drops the live sources and GPU textures of documents that are no longer open.
    fn release_closed(&mut self) {
        let docs = self.session.documents();
        self.live.retain(|_, s| docs.iter().any(|d| d.doc.id == s.doc));
        if let Renderer::Gpu(gpu) = &mut *self.renderer.borrow_mut() {
            gpu.retain_live(|id| self.live.contains_key(&id));
            gpu.compositor.retain_docs(|id| docs.iter().any(|d| d.doc.id == id));
        }
    }
}

/// The CPU composite, copied out of wasm memory.
fn composite(doc: &Document) -> Result<ImageData, JsValue> {
    let image = photocraft_compose::flatten(doc).to_rgba8();
    ImageData::new_with_js_u8_clamped_array_and_sh(&js_sys::Uint8ClampedArray::from(&image.pixels[..]), image.width, image.height)
}

fn to_js(v: &serde_json::Value) -> Result<JsValue, JsError> {
    js_sys::JSON::parse(&v.to_string()).map_err(|_| err("result is not JSON"))
}
