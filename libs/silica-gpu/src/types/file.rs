use crate::ZipArchiveMmap;
use crate::error::SilicaError;
use crate::tiling::CanvasTiling;
use crate::types::{hierarchy::SilicaHierarchy, layer::SilicaLayer};
use rayon::{iter::ParallelDrainRange, prelude::ParallelIterator};
use silica::ns_archive::NsArchive;
use std::collections::HashSet;
use std::io::Cursor;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use zip::read::ZipArchive;

#[derive(Debug, Clone, PartialEq)]
pub struct ProcreateFile {
    info: silica::ProcreateFile,
    pub composite: Option<SilicaLayer>,
    pub layers: Vec<SilicaHierarchy>,
}

impl std::ops::Deref for ProcreateFile {
    type Target = silica::ProcreateFile;

    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

impl std::ops::DerefMut for ProcreateFile {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.info
    }
}

pub struct ProcreateFileAtlas {
    pub atlas_texture: wgpu::Texture,
    pub canvas_tiling: CanvasTiling,
    /// Bytes written with `write_texture` since the last queue submit.
    pending_upload_bytes: AtomicU64,
}

/// wgpu holds every `write_texture` in staging memory until the next queue
/// submit. Submitting after this many bytes stops a large file from staging
/// a second copy of its whole atlas before the first render.
const UPLOAD_FLUSH_BYTES: u64 = 64 * 1024 * 1024;

/// A decoded tile of pixel data waiting to be written into the atlas.
pub struct TileUpload {
    pub origin: wgpu::Origin3d,
    pub size: wgpu::Extent3d,
    /// Tightly packed RGBA8 pixels.
    pub data: Vec<u8>,
}

/// The CPU-only half of loading a Procreate file.
///
/// Holds no GPU resources, so it can be moved to a worker thread
/// (including Web Workers, where WebGPU objects are unavailable).
pub struct ProcreateFileDecoder {
    info: silica::ProcreateFile,
    tiling: CanvasTiling,
}

impl ProcreateFile {
    /// Load a Procreate file, uploading tiles to the GPU as they are decoded.
    ///
    /// Unavailable on threaded wasm, where WebGPU objects can't be shared
    /// with the workers doing the decoding.
    #[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
    pub fn open(
        bytes: &[u8],
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(Self, ProcreateFileAtlas), SilicaError> {
        let (decoder, atlas) = Self::prepare(bytes, device)?;
        let file = decoder.decode(bytes, &|tile| atlas.upload(queue, &tile))?;
        Ok((file, atlas))
    }

    /// Parse the document metadata and allocate the atlas texture.
    ///
    /// Tile decoding is deferred to [`ProcreateFileDecoder::decode`].
    pub fn prepare(
        bytes: &[u8],
        device: &wgpu::Device,
    ) -> Result<(ProcreateFileDecoder, ProcreateFileAtlas), SilicaError> {
        let decoder = ProcreateFileDecoder::new(bytes, &device.limits())?;
        let tiling = decoder.tiling;

        let atlas_texture = Self::empty_layers(
            device,
            tiling.size * tiling.atlas.cols,
            tiling.size * tiling.atlas.rows,
            tiling.atlas.layers, // Make it an array
        );

        Ok((
            decoder,
            ProcreateFileAtlas {
                atlas_texture,
                canvas_tiling: tiling,
                pending_upload_bytes: AtomicU64::new(0),
            },
        ))
    }

    pub fn layer_count(&self, include_groups: bool) -> u32 {
        self.layers
            .iter()
            .map(|layer| layer.layer_count(include_groups))
            .sum()
    }

    pub fn empty_layers(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        layers: u32,
    ) -> wgpu::Texture {
        const TEX_DIM: wgpu::TextureDimension = wgpu::TextureDimension::D2;
        const TEX_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

        device.create_texture(&wgpu::TextureDescriptor {
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TEX_DIM,
            format: TEX_FORMAT,
            view_formats: &[
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureFormat::Rgba8UnormSrgb,
            ],
            usage: wgpu::TextureUsages::COPY_DST
                .union(wgpu::TextureUsages::COPY_SRC)
                .union(wgpu::TextureUsages::TEXTURE_BINDING),
            label: None,
        })
    }
}

impl ProcreateFileDecoder {
    /// Parse the document metadata and lay out the atlas for a device with
    /// `limits`. Needs no GPU.
    ///
    /// Fails if the archive, its document, or the canvas it describes is
    /// larger than we are willing or able to load.
    pub fn new(bytes: &[u8], limits: &wgpu::Limits) -> Result<Self, SilicaError> {
        silica::limits::check_archive_size(bytes.len() as u64)?;
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;

        let nka: NsArchive = {
            let mut document = archive.by_name("Document.archive")?;
            let declared_size = document.size();
            let buf = silica::limits::read_bounded(
                &mut document,
                declared_size,
                "Document.archive",
                silica::limits::MAX_DOCUMENT_ARCHIVE_BYTES,
            )?;

            NsArchive::from_reader(Cursor::new(buf))?
        };

        let info = silica::ProcreateFile::from_ns(&nka)?;

        // Only layer, mask and composite tiles go into the atlas. The archive
        // also holds thumbnails and timelapse video, which aren't loaded.
        let chunk_count = {
            let mut uuids = HashSet::new();
            collect_layer_uuids(&info.layers, &mut uuids);
            if let Some(composite) = &info.composite {
                uuids.insert(composite.uuid.as_str());
            }
            let mut tiles: u32 = 0;
            for name in archive.file_names() {
                if name?
                    .split_once('/')
                    .is_some_and(|(dir, _)| uuids.contains(dir))
                {
                    tiles = tiles.checked_add(1).ok_or(SilicaError::CorruptedFormat)?;
                }
            }
            // Atlas slot 0 is reserved as an empty tile.
            tiles.checked_add(1).ok_or(SilicaError::CorruptedFormat)?
        };

        let tiling = CanvasTiling::new(info.size, info.tile_size, chunk_count, limits)?;

        Ok(ProcreateFileDecoder { info, tiling })
    }

    /// Decompress every tile in the archive in parallel on the rayon pool.
    ///
    /// `upload` is called once per tile, from whichever rayon thread
    /// decoded it; an error from it stops decoding and is returned.
    /// `bytes` must be the same archive given to [`ProcreateFile::prepare`].
    pub fn decode(
        self,
        bytes: &[u8],
        upload: &(dyn Fn(TileUpload) -> Result<(), SilicaError> + Sync),
    ) -> Result<ProcreateFile, SilicaError> {
        let Self { mut info, tiling } = self;

        let archive: ZipArchiveMmap<'_> = ZipArchive::new(Cursor::new(bytes))?;
        let file_names = archive.file_names().collect::<Result<Vec<_>, _>>()?;

        let params = crate::params::LoadParams {
            archive: &archive,
            file_names,
            tiling,
            upload,
            chunk_id_counter: AtomicU32::new(1),
            layer_id_counter: AtomicU32::new(0),
        };

        Ok(ProcreateFile {
            composite: info
                .composite
                .take()
                .map(|composite| SilicaLayer::load(composite, &params, false))
                .transpose()?,
            layers: info
                .layers
                .par_drain(..)
                .map(|ir| SilicaHierarchy::load(ir, &params))
                .collect::<Result<_, _>>()?,
            info,
        })
    }
}

impl ProcreateFileAtlas {
    /// Replace a section of the atlas with a decoded tile.
    ///
    /// Fails without writing anything if the tile doesn't fit inside the
    /// atlas texture or its data is the wrong length.
    pub fn upload(&self, queue: &wgpu::Queue, tile: &TileUpload) -> Result<(), SilicaError> {
        let texture = &self.atlas_texture;
        check_upload_bounds(texture.size(), tile)?;
        queue.write_texture(
            // Tells wgpu where to copy the pixel data
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: tile.origin,
                aspect: wgpu::TextureAspect::All,
            },
            // The actual pixel data
            &tile.data,
            // The layout of the texture
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * tile.size.width),
                rows_per_image: Some(tile.size.height),
            },
            tile.size,
        );

        let size = tile.data.len() as u64;
        let pending = self.pending_upload_bytes.fetch_add(size, Ordering::Relaxed) + size;
        if pending >= UPLOAD_FLUSH_BYTES
            && self
                .pending_upload_bytes
                .compare_exchange(pending, 0, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            // An empty submit flushes the queued writes and lets wgpu free
            // their staging memory once the GPU has copied them.
            queue.submit([]);
        }
        Ok(())
    }
}

/// Fail unless `tile` lies inside a texture of `texture_size` and carries
/// exactly the RGBA8 bytes its extent needs.
fn check_upload_bounds(texture_size: wgpu::Extent3d, tile: &TileUpload) -> Result<(), SilicaError> {
    let fits =
        |origin: u32, len: u32, max: u32| origin.checked_add(len).is_some_and(|end| end <= max);
    let expected_len = u64::from(tile.size.width) * u64::from(tile.size.height) * 4;
    if !fits(tile.origin.x, tile.size.width, texture_size.width)
        || !fits(tile.origin.y, tile.size.height, texture_size.height)
        || tile.size.depth_or_array_layers != 1
        || tile.origin.z >= texture_size.depth_or_array_layers
        || tile.data.len() as u64 != expected_len
    {
        return Err(SilicaError::ChunkUploadOutOfBounds);
    }
    Ok(())
}

/// Collect the UUIDs of every layer and mask, whose tiles live in the
/// archive directory of the same name.
fn collect_layer_uuids<'a>(layers: &'a [silica::SilicaHierarchy], uuids: &mut HashSet<&'a str>) {
    for layer in layers {
        match layer {
            silica::SilicaHierarchy::Layer(layer) => {
                uuids.insert(layer.uuid.as_str());
                if let Some(mask) = &layer.mask {
                    uuids.insert(mask.uuid.as_str());
                }
            }
            silica::SilicaHierarchy::Group(group) => collect_layer_uuids(&group.children, uuids),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(x: u32, y: u32, z: u32, width: u32, height: u32) -> TileUpload {
        TileUpload {
            origin: wgpu::Origin3d { x, y, z },
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            data: vec![0; (width * height * 4) as usize],
        }
    }

    #[test]
    fn upload_bounds_are_checked() {
        let texture = wgpu::Extent3d {
            width: 512,
            height: 256,
            depth_or_array_layers: 2,
        };
        assert!(check_upload_bounds(texture, &tile(256, 0, 1, 256, 256)).is_ok());
        assert!(check_upload_bounds(texture, &tile(257, 0, 0, 256, 256)).is_err());
        assert!(check_upload_bounds(texture, &tile(0, 1, 0, 256, 256)).is_err());
        assert!(check_upload_bounds(texture, &tile(0, 0, 2, 256, 256)).is_err());
        assert!(check_upload_bounds(texture, &tile(u32::MAX, 0, 0, 2, 2)).is_err());

        let mut short = tile(0, 0, 0, 4, 4);
        short.data.pop();
        assert!(check_upload_bounds(texture, &short).is_err());
    }
}
