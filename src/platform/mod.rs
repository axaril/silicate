//! Platform-specific code.
//!
//! [`native`] and [`web`] expose the same API, so the rest of the crate can
//! use `crate::platform::*` without `cfg` attributes:
//!
//! - [`Runtime`]: spawns async tasks (tokio on native, the browser's event
//!   loop on web).
//! - [`FileSource`]: where a file to load comes from, and
//!   [`FileSource::open`] to get its bytes, read with `FileBytes::reader`.
//! - [`workers_available`]: whether the rayon pool can run work in the
//!   background.
//! - [`FileSource::pick`] and [`FileSource::from_dropped`]: get a file from
//!   the user.
//! - [`SaveTarget`]: where to write an exported file, from
//!   [`SaveTarget::pick_image`] or [`SaveTarget::pick`].

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::*;

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::*;

/// Run CPU-heavy work on the rayon pool, or right away on this thread if
/// there is no pool (wasm builds without threads).
pub fn run_on_workers<T: Send + 'static>(
    job: impl FnOnce() -> T + Send + 'static,
) -> tokio::sync::oneshot::Receiver<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let run = move || {
        let _ = tx.send(job());
    };
    if workers_available() {
        rayon::spawn(run);
    } else {
        run();
    }
    rx
}

/// Formats a whole document can be exported to.
#[derive(Clone, Copy, Debug)]
pub enum BytesFormat {
    Zip,
    Psd,
}

impl BytesFormat {
    pub fn extension(self) -> &'static str {
        match self {
            BytesFormat::Zip => "zip",
            BytesFormat::Psd => "psd",
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn mime_type(self) -> &'static str {
        match self {
            BytesFormat::Zip => "application/zip",
            BytesFormat::Psd => "image/vnd.adobe.photoshop",
        }
    }
}
