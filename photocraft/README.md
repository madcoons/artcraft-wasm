# @madcoons/photocraft-wasm

The [PhotoCraft](https://github.com/storytold/photocraft) image engine compiled to WebAssembly, as the npm
package `@madcoons/photocraft-wasm`: open a file from its bytes, run any engine command, and draw the
composite to a canvas, without a server. It draws with WebGPU where the browser has it, and on the CPU otherwise.

> **Unofficial.** This is independent packaging of PhotoCraft's engine; it isn't made or endorsed by the
> PhotoCraft authors.

## Install

Each [release](https://github.com/madcoons/artcraft-wasm/releases) attaches the package as a `.tgz`. Install it
by URL:

```json
"dependencies": {
  "@madcoons/photocraft-wasm": "https://github.com/madcoons/artcraft-wasm/releases/download/photocraft-v0.24.602/madcoons-photocraft-wasm-0.24.602.tgz"
}
```

The wasm is about 44 MB (18 MB as a gzip download); PhotoCraft 0.17.0's is 27 MB (10 MB). It loads only when you call `init()`, so keep it out of your
main bundle by using it from a worker or a lazily loaded module.

**Vite:** exclude the package from dependency pre-bundling, or the dev server can't find the `.wasm`:

```js
optimizeDeps: { exclude: ["@madcoons/photocraft-wasm"] }
```

## API

In a worker, with a canvas from `canvasElement.transferControlToOffscreen()`:

```ts
import init, { Editor } from "@madcoons/photocraft-wasm";

await init();
const editor = await Editor.create(canvas); // an OffscreenCanvas without a context
editor.renderer; // "webgpu" or "cpu"

editor.openBytesAs("mockup.psd", new Uint8Array(await file.arrayBuffer()));
const doc = editor.execute("document.inspect", {}); // { width, height, layers, ... }
editor.execute("image.imageSize", { percent: 50 });

editor.execute("layer.fill.solidColor.set", { layer: 42, color: "#ff0000" });
editor.draw();
```

| Method | What it does |
|---|---|
| `Editor.create(canvas)` | Makes an editor that draws to `canvas`, with WebGPU if the browser gives a device and on the CPU otherwise. The canvas must not have a context yet. |
| `renderer` | What draws: `"webgpu"` or `"cpu"`. It never changes. |
| `openBytesAs(name, bytes, ext?)` | Opens a file and makes it the active document. Decoded by `name`'s extension, or by `ext`. Returns `{ document, color, warnings }`. |
| `execute(id, params)` | Runs an engine command by id with JSON params and returns its JSON result. The commands are PhotoCraft's (`photocraft-cli` lists them). |
| `draw()` | Composites the active document to the canvas and sizes the canvas to it. Clears the canvas when no document is open. |
| `setLiveSource(layer, canvas?)` | Draws `canvas`, an `OffscreenCanvas`, in place of a smart object's contents; without one, shows the contents again. See below. |
| `readPixels()` | The active document as `ImageData` (straight RGBA8), composited on the CPU: exact and slow, for tests and export. |
| `restore()` | Gets a new GPU device after the old one was lost. See below. |
| `free()` | Releases the editor, its documents and its GPU memory. A closed document's GPU memory (`file.close`) is released too, once JavaScript collects its garbage. |

`create` and `restore` return promises; everything else is synchronous.

### Live smart objects

Another engine can render a smart object's contents while PhotoCraft composites the document around it, with its
masks, blend modes, clipping and the layers above:

```ts
editor.setLiveSource(42, engineCanvas); // a smart object's layer id, and an OffscreenCanvas

function frame() {
  engine.render(); // 2D, WebGL or WebGPU, drawing to engineCanvas
  editor.draw(); // in the same task: a WebGL or WebGPU canvas loses its frame when the task ends
  requestAnimationFrame(frame);
}
```

- **Every `draw()` takes the canvas's current frame**, straight on the GPU. The canvas is stretched to the smart
  object's contents, so give it their aspect ratio and about the size they have in the document: much larger
  shimmers, much smaller blurs.
- **It follows the smart object's transform**, including perspective, and later edits and undo.
- **It needs WebGPU.** `setLiveSource` throws when `renderer` is `"cpu"`. A document WebGPU can't composite shows
  the smart object's own pixels, as `readPixels()` always does.
- **No warps, frames or visible smart filters.** `setLiveSource` throws for those; a smart object that gets one later
  shows its own pixels until it's gone.
- **Layer effects follow the contents' box**, not what's transparent in the canvas.
- **An engine in another thread** can send an `ImageBitmap` each frame: put it in an `OffscreenCanvas` with a
  `bitmaprenderer` context (`transferFromImageBitmap`) and make that the live source.

### When the GPU device is lost

A driver reset or a crashed GPU process loses the device. `draw()` then throws an error whose `name` is
`"DeviceLostError"`. The open documents are kept:

```ts
try {
  editor.draw();
} catch (error) {
  if (error.name !== "DeviceLostError") throw error;
  await editor.restore(); // rejects if the browser gives no device; you can call it again
  editor.draw();
}
```

The browser reports a loss between tasks, so the `draw()` during which it happens can still return normally.

After any other GPU error, such as running out of memory, `draw()` doesn't throw: it composites on the CPU from then
on. `restore()` makes it use the GPU again.

### Things to know

- **Single-threaded.** Every synchronous call blocks until it's done, so run the editor in a Web Worker. Several
  editors, each with its own canvas, can share one worker.
- **The canvas is the editor's.** Don't take a context from it or set its size.
- **WebGPU doesn't cover every document.** The few it can't composite (Multichannel mode, some effects with
  noise) are composited on the CPU and shown on the same canvas. That's as slow as the CPU renderer, not an error.
- **WebGPU limits the size.** `draw()` throws when a side is larger than the GPU's texture limit, 8192 or 16384
  pixels on most GPUs.
- **sRGB only.** Pixels are the document's values unconverted, which is right for RGB documents in sRGB. CMYK or
  other colour profiles come out wrong.
- **No filesystem.** Commands that take a path (`file.open`, `file.save` and the like) fail; open files with
  `openBytesAs`.
- **CPU cost grows with pixels.** Without WebGPU, a draw composites the whole document on one thread. Shrink large
  files with `image.imageSize` first when you only need a preview.

### Migrating from revision 1

Packages at revision 1 (`0.11.101`, `0.24.601`) had `new Editor()` and handed out pixels in wasm memory:

| Before | Now |
|---|---|
| `new Editor()` | `await Editor.create(canvas)` |
| `render()`, then `putImageData` from `framePtr()` and `frameLen()` | `draw()` |
| `render()` to get the pixels | `readPixels()`, a copy that stays valid |
| `render()`'s `{ width, height }` | `canvas.width` and `canvas.height` after `draw()` |

`openBytesAs`, `execute` and `free` are the same.

## Versions

A package version is the upstream PhotoCraft version with a two-digit packaging revision appended to the patch
number (`photocraft/package-version.sh`): at revision 1, PhotoCraft 0.11.1 is `0.11.101` and 0.14.0 is `0.14.1`.
The revision is ours, not upstream's: it counts packagings of the same PhotoCraft code, and lives in
`photocraft/REVISION` (1-99), the only place it's set.

## The PhotoCraft patch

Live smart objects need a hook PhotoCraft doesn't have: `Compositor::set_external_layers`, which draws a layer from
the caller's texture. `upstream.patch` adds it. `upstream.sh` clones PhotoCraft at the version in
`PHOTOCRAFT_VERSION` into `upstream/` (not committed) and applies the patch; `build.sh` and `bump.sh` run it.

When a new PhotoCraft version changes that code, `git apply` fails and the version isn't released. To fix it, resolve
the patch in `upstream/` and save it with `git -C upstream diff > upstream.patch`, checking it against every version from
`MIN_VERSION` on, as they all use the same patch.

## Building

You need [rustup](https://rustup.rs) and Node.js. `rust-toolchain.toml` picks the compiler and adds the wasm
target.

```sh
photocraft/build.sh   # writes photocraft/pkg/ and photocraft/madcoons-photocraft-wasm-0.0.0.tgz
```

`test/live.html` checks live smart objects in a browser with WebGPU: serve this folder and open it after a build.
CI doesn't run it.
`test/demo.html` shows them, in a small scene or in a PSD you open.

`Cargo.toml`'s `version` is a `0.0.0` placeholder, so a local build is never mistaken for a release. To build a
release locally, run `photocraft/bump.sh 0.14.0` first (and don't commit what it changes).

## Releasing

**Releases need no commits.** Every day `photocraft-release.yml` lists the upstream stable releases from
`MIN_VERSION` (set in that workflow) on that are at least 24 hours old and have no `photocraft-v<version>` release here yet
(`photocraft/missing-releases.sh`). For each, it checks out `main`, applies `photocraft/bump.sh <version>` to the
checkout, builds, and creates the release with the `.tgz` attached; the tag is made at that `main` commit
(`photocraft/release.sh`). `main` keeps whatever version `PHOTOCRAFT_VERSION` names; that's only what CI and
local builds use.

If a version fails to build, it isn't released and the next day's run tries it again; fix the code on `main` and
it goes out. Run the workflow by hand from the Actions tab to release now, optionally for one version without
the 24-hour wait.

**A packaging fix** (the wrapper, the build, the licence files): fix it on `main` and raise `photocraft/REVISION`
in the same change. The next run releases every version from `MIN_VERSION` on again at the new revision, e.g.
`0.24.6` at revision 2 as `photocraft-v0.24.602`, because none of them has a release at that revision yet. Raise
`MIN_VERSION` too to leave older versions at their last revision.

Turn on immutable releases in the repository settings, so a published file can't be replaced under a lockfile
that pins its checksum.

## License

This package's own code is MIT (the repository's `LICENSE`). It contains compiled PhotoCraft code, which is MIT
OR Apache-2.0; its license and notice are in `photocraft/third-party/` and ship in the package as
`LICENSE-PHOTOCRAFT-MIT`, `LICENSE-PHOTOCRAFT-APACHE` and `NOTICE-PHOTOCRAFT`.
