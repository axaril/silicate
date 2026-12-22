use super::{BytesFormat, ExportedImage};
use silica_gpu::error::SilicaError;
use silica_gpu::sparse::SparseFile;
use wasm_bindgen_futures::JsFuture;
use web_sys::js_sys::wasm_bindgen::JsCast as _;
use web_sys::js_sys::wasm_bindgen::closure::Closure;
use web_sys::js_sys::{self, wasm_bindgen::JsValue};
use web_sys::{Request, RequestInit, RequestMode, Response};

/// Spawns async tasks on the browser's event loop.
pub struct Runtime;

impl Runtime {
    pub fn new() -> Self {
        Self
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'static,
    {
        wasm_bindgen_futures::spawn_local(future);
    }
}

/// Where a file to load comes from.
pub enum FileSource {
    /// A file the browser holds, on disk where it can. Only the parts that
    /// are needed get copied into wasm memory, which never shrinks.
    Blob(web_sys::Blob),
}

/// The contents of an opened [`FileSource`].
pub type FileBytes = SparseFile;

impl FileSource {
    pub async fn open(self) -> Result<FileBytes, SilicaError> {
        let Self::Blob(blob) = self;
        let file = SparseFile::fetch(blob.size() as u64, async |range| {
            Self::read_blob(&blob, range).await.map_err(|err| {
                silica_gpu::sparse::Error::Io(std::io::Error::other(format!("{err:?}")))
            })
        })
        .await?;
        log::info!(
            "Read {} of {} bytes from the file",
            file.loaded_bytes(),
            file.file_len()
        );
        Ok(file)
    }

    /// Ask the user for a file to open. Returns `Ok(None)` if they cancel.
    pub async fn pick() -> Result<Option<Self>, String> {
        match Self::show_picker().await {
            Ok(file) => Ok(file.map(|file| Self::Blob(file.into()))),
            Err(err) => Err(format!("{err:?}")),
        }
    }

    /// Turn a file dropped onto the page into a [`FileSource`].
    pub async fn from_dropped(file: egui::DroppedFileHandle) -> Result<Self, String> {
        let file = file.web_file().ok_or("not a browser file")?;
        Ok(Self::Blob(file.clone().into()))
    }

    /// Download the demo file.
    pub async fn fetch_demo() -> Result<Self, JsValue> {
        Self::fetch_blob("demo/reference.procreate")
            .await
            .map(Self::Blob)
    }

    /// Show the file picker popup.
    ///
    /// Returns `Ok(None)` if the user cancels. Browsers only open the native
    /// picker from inside a tap or click handler, but egui handles input a frame
    /// later. Desktop browsers allow that delay; iOS Safari ignores the request.
    /// So this shows a popup whose button *is* the file input, which works on
    /// every browser at the cost of one extra tap. (rfd's web picker has the same
    /// problem, which is why it isn't used here.)
    async fn show_picker() -> Result<Option<web_sys::File>, JsValue> {
        let window = web_sys::window().expect("no global `window` exists");
        let document = window.document().expect("no document on window");
        let body = document.body().expect("document should have a body");

        let overlay = document.create_element("div")?;
        overlay.set_class_name("silicate-picker");
        overlay.set_inner_html(PICKER_HTML);

        let input: web_sys::HtmlInputElement = overlay
            .query_selector("input")?
            .expect("picker has an input")
            .dyn_into()?;
        let cancel = overlay
            .query_selector("button")?
            .expect("picker has a cancel button");

        // Resolves with `true` once a file is chosen, `false` on cancel.
        let chosen = js_sys::Promise::new(&mut |resolve, _reject| {
            let on_change = {
                let resolve = resolve.clone();
                Closure::<dyn FnMut()>::new(move || {
                    resolve.call1(&JsValue::NULL, &JsValue::TRUE).ok();
                })
            };
            let on_cancel = Closure::<dyn FnMut()>::new(move || {
                resolve.call1(&JsValue::NULL, &JsValue::FALSE).ok();
            });

            input
                .add_event_listener_with_callback("change", on_change.as_ref().unchecked_ref())
                .ok();
            // Fired when the native picker is dismissed without a choice.
            input
                .add_event_listener_with_callback("cancel", on_cancel.as_ref().unchecked_ref())
                .ok();
            cancel
                .add_event_listener_with_callback("click", on_cancel.as_ref().unchecked_ref())
                .ok();

            // The listeners die with the overlay; leaking two small closures per
            // dialog avoids them being dropped while the DOM can still call them.
            on_change.forget();
            on_cancel.forget();
        });

        body.append_child(&overlay)?;
        let chosen = JsFuture::from(chosen).await;
        overlay.remove();

        if !chosen?.is_truthy() {
            return Ok(None);
        }
        Ok(input.files().and_then(|files| files.get(0)))
    }

    async fn fetch_blob(resource_name: &str) -> Result<web_sys::Blob, JsValue> {
        let opts = RequestInit::new();
        opts.set_method("GET");
        opts.set_mode(RequestMode::Cors);

        let request = Request::new_with_str_and_init(resource_name, &opts)?;

        request
            .headers()
            .set("Accept", "application/octet-stream")?;

        let window = web_sys::window().expect("no global `window` exists");
        let resp_value = JsFuture::from(window.fetch_with_request(&request)).await?;

        let resp: Response = resp_value.dyn_into().expect("Response object expected");

        JsFuture::from(resp.blob()?).await?.dyn_into()
    }

    /// Copy part of a blob into memory.
    async fn read_blob(blob: &web_sys::Blob, range: std::ops::Range<u64>) -> Result<Vec<u8>, JsValue> {
        let part = blob.slice_with_f64_and_f64(range.start as f64, range.end as f64)?;
        let buffer = JsFuture::from(part.array_buffer()).await?;
        Ok(js_sys::Uint8Array::new(&buffer).to_vec())
    }
}

/// Whether the rayon pool can run decoding in the background.
pub fn decode_on_workers() -> bool {
    threads_enabled()
}

/// Exported files are offered as a browser download.
pub struct SaveTarget {
    file_name: String,
    mime_type: &'static str,
}

impl SaveTarget {
    /// Browsers choose the download location themselves, so this never cancels.
    pub async fn pick() -> Option<Self> {
        Some(Self {
            file_name: "image.png".to_owned(),
            mime_type: "image/png",
        })
    }

    /// Browsers choose the download location themselves, so this never cancels.
    pub async fn pick_bytes(file_name: &str, format: BytesFormat) -> Option<Self> {
        Some(Self {
            file_name: file_name.to_owned(),
            mime_type: format.mime_type(),
        })
    }

    /// A name for the target, for messages to the user.
    pub fn name(&self) -> String {
        self.file_name.clone()
    }

    /// Encode the image as PNG and download it.
    pub async fn save(self, image: ExportedImage) -> Result<(), String> {
        let mut writer = std::io::Cursor::new(Vec::new());
        image
            .write_to(&mut writer, image::ImageFormat::Png)
            .map_err(|err| err.to_string())?;
        self.download(writer.get_ref())
            .await
            .map_err(|err| format!("{err:?}"))
    }

    /// Download the bytes as-is.
    pub async fn save_bytes(self, bytes: Vec<u8>) -> Result<(), String> {
        self.download(&bytes)
            .await
            .map_err(|err| format!("{err:?}"))
    }

    async fn download(&self, bytes: &[u8]) -> Result<(), JsValue> {
        let byte_array = js_sys::Uint8Array::from(bytes);
        log::debug!(
            "Created Uint8Array from bytes, length: {}",
            byte_array.length()
        );

        let array = {
            let array = js_sys::Array::new();
            array.push(&byte_array);
            array
        };

        let options = {
            let options = web_sys::BlobPropertyBag::new();
            options.set_type(self.mime_type);
            options
        };

        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&array, &options)?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)?;
        let window = web_sys::window().expect("no global `window` exists");

        let document = window.document().expect("no document on window");
        let link = {
            let link = document
                .create_element("a")?
                .dyn_into::<web_sys::HtmlAnchorElement>()?;
            link.set_href(&url);
            link.set_download(&self.file_name);
            link.set_inner_text("Click here to download the file");
            link
        };
        let body = document.body().expect("document should have a body");
        let node = body.append_child(&link)?;
        link.click();

        web_sys::Url::revoke_object_url(&url)?;

        body.remove_child(&node)?;

        Ok(())
    }
}

const PICKER_HTML: &str = r#"
<style>
    .silicate-picker {
        position: fixed; inset: 0; z-index: 1000;
        display: flex; align-items: center; justify-content: center;
        background: rgba(0, 0, 0, 0.4);
        font-family: system-ui, sans-serif;
    }
    .silicate-picker-card {
        display: flex; flex-direction: column; gap: 12px;
        min-width: 240px; padding: 20px; border-radius: 12px;
        background: #f8f8f8; color: #1b1b1b;
    }
    .silicate-picker-card p { margin: 0; font-size: 16px; }
    .silicate-picker-card label, .silicate-picker-card button {
        padding: 10px; border: none; border-radius: 8px;
        font: inherit; font-size: 15px; text-align: center; cursor: pointer;
    }
    .silicate-picker-card label { background: #2a7de1; color: white; }
    .silicate-picker-card button { background: transparent; color: inherit; }
    .silicate-picker-card input {
        position: absolute; width: 1px; height: 1px; opacity: 0;
    }
    @media (prefers-color-scheme: dark) {
        .silicate-picker-card { background: #2b2b2b; color: #f0f0f0; }
    }
</style>
<div class="silicate-picker-card">
    <p>Open a Procreate file.</p>
    <label>Choose file…<input type="file"></label>
    <button type="button">Cancel</button>
</div>
"#;

static THREADS_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the rayon pool is backed by Web Workers.
pub fn threads_enabled() -> bool {
    THREADS_ENABLED.load(std::sync::atomic::Ordering::Acquire)
}

/// Spawn one Web Worker per logical core to back the global rayon pool.
///
/// Must be called before anything else touches rayon, or rayon will fall
/// back to a single-threaded pool.
#[cfg(feature = "wasm-threads")]
pub async fn init_thread_pool() {
    let window = web_sys::window().expect("no global `window` exists");
    let isolated = js_sys::Reflect::get(&window, &JsValue::from_str("crossOriginIsolated"))
        .is_ok_and(|v| v.is_truthy());
    if !isolated {
        log::warn!("Page is not cross-origin isolated; decoding on the main thread");
        return;
    }

    let threads = window.navigator().hardware_concurrency().max(1.0) as usize;
    match JsFuture::from(wasm_bindgen_rayon::init_thread_pool(threads)).await {
        Ok(_) => {
            log::info!("Started rayon pool with {threads} workers");
            THREADS_ENABLED.store(true, std::sync::atomic::Ordering::Release);
        }
        Err(err) => log::error!("Failed to start rayon pool: {err:?}"),
    }
}
