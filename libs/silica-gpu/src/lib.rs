pub mod error;

mod params;
mod tiling;
mod types;

/// Random access to the bytes of a `.procreate` archive.
///
/// Decoding clones the reader for every tile, so it should be cheap to clone,
/// like a [`std::io::Cursor`] over a byte slice.
pub trait ArchiveReader: std::io::Read + std::io::Seek + Clone + Send + Sync {}

impl<R: std::io::Read + std::io::Seek + Clone + Send + Sync> ArchiveReader for R {}

pub use types::{
    file::ProcreateFile, file::ProcreateFileAtlas, file::ProcreateFileDecoder, file::TileUpload,
    group::SilicaGroup, hierarchy::SilicaHierarchy, layer::SilicaLayer,
};

pub use silica::{sparse, BlendingMode, Flipped, Orientation};
