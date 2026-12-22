use super::{BytesFormat, ExportedImage};
use silica_gpu::error::SilicaError;
use std::fs::OpenOptions;
use std::path::PathBuf;

/// Spawns async tasks on a multi-threaded tokio runtime.
pub struct Runtime {
    rt: tokio::runtime::Runtime,
}

impl Runtime {
    pub fn new() -> Self {
        Self {
            rt: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime creation successful"),
        }
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.rt.spawn(future);
    }
}

/// Where a file to load comes from.
pub enum FileSource {
    /// A file on disk, memory-mapped while it decodes.
    Path(PathBuf),
}

/// The contents of an opened [`FileSource`].
pub struct FileBytes(memmap2::Mmap);

impl FileBytes {
    /// Random access to the file.
    pub fn reader(&self) -> std::io::Cursor<&[u8]> {
        std::io::Cursor::new(&self.0)
    }
}

impl FileSource {
    pub async fn open(self) -> Result<FileBytes, SilicaError> {
        match self {
            Self::Path(path) => {
                let file = OpenOptions::new().read(true).write(false).open(path)?;
                // SAFETY: the mapping is only read. Another process modifying
                // the file while it decodes could produce garbage tiles, but
                // the decoder bounds-checks everything it reads.
                Ok(FileBytes(unsafe { memmap2::Mmap::map(&file)? }))
            }
        }
    }

    /// Ask the user for a file to open. Returns `Ok(None)` if they cancel.
    pub async fn pick() -> Result<Option<Self>, String> {
        let handle = rfd::AsyncFileDialog::new()
            .add_filter("All Files", &["*"])
            .add_filter("Procreate Files", &["procreate"])
            .pick_file()
            .await;

        Ok(handle.map(|handle| Self::Path(handle.path().to_path_buf())))
    }

    /// Turn a file dropped onto the window into a [`FileSource`].
    pub async fn from_dropped(file: egui::DroppedFileHandle) -> Result<Self, String> {
        Ok(Self::Path(file.path().to_path_buf()))
    }
}

/// Whether the rayon pool can run decoding in the background.
pub fn decode_on_workers() -> bool {
    true
}

/// Where an exported image will be written.
pub struct SaveTarget {
    handle: rfd::FileHandle,
}

impl SaveTarget {
    /// Ask the user where to save an image. Returns `None` if they cancel.
    pub async fn pick() -> Option<Self> {
        rfd::AsyncFileDialog::new()
            .add_filter("png", image::ImageFormat::Png.extensions_str())
            .add_filter("jpeg", image::ImageFormat::Jpeg.extensions_str())
            .add_filter("tga", image::ImageFormat::Tga.extensions_str())
            .add_filter("tiff", image::ImageFormat::Tiff.extensions_str())
            .add_filter("webp", image::ImageFormat::WebP.extensions_str())
            .add_filter("bmp", image::ImageFormat::Bmp.extensions_str())
            .save_file()
            .await
            .map(|handle| Self { handle })
    }

    /// Ask the user where to save a file of the given format, suggesting
    /// `file_name`. Returns `None` if they cancel.
    pub async fn pick_bytes(file_name: &str, format: BytesFormat) -> Option<Self> {
        rfd::AsyncFileDialog::new()
            .add_filter(format.extension(), &[format.extension()])
            .set_file_name(file_name)
            .save_file()
            .await
            .map(|handle| Self { handle })
    }

    /// A name for the target, for messages to the user.
    pub fn name(&self) -> String {
        self.handle.file_name()
    }

    /// Write the image, in the format implied by the chosen file extension.
    pub async fn save(self, image: ExportedImage) -> Result<(), String> {
        let path = self.handle.path().to_path_buf();
        log::info!("Saving the file to {}", path.display());
        tokio::task::spawn_blocking(move || image.save(path))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| err.to_string())
    }

    /// Write the bytes as-is.
    pub async fn save_bytes(self, bytes: Vec<u8>) -> Result<(), String> {
        let path = self.handle.path().to_path_buf();
        log::info!("Saving the file to {}", path.display());
        tokio::task::spawn_blocking(move || std::fs::write(path, bytes))
            .await
            .map_err(|err| err.to_string())?
            .map_err(|err| err.to_string())
    }
}
