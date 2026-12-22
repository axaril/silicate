use crate::{ArchiveReader, error::SilicaError, params::LoadParams, types::file::TileUpload};
use rayon::{iter::IntoParallelRefIterator, prelude::ParallelIterator};
use std::num::NonZeroU32;

#[derive(Debug, Clone, PartialEq)]
pub struct SilicaChunk {
    pub col: u32,
    pub row: u32,
    pub atlas_index: NonZeroU32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SilicaImageData {
    pub chunks: Vec<SilicaChunk>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SilicaLayer {
    info: silica::SilicaLayer,
    pub image: SilicaImageData,
    pub mask: Option<Box<SilicaLayer>>,
    pub id: u32,
}

impl std::ops::Deref for SilicaLayer {
    type Target = silica::SilicaLayer;

    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

impl std::ops::DerefMut for SilicaLayer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.info
    }
}

impl SilicaLayer {
    const RGBA_CHANNEL_COUNT: usize = 4;

    fn parse_chunk_str(chunk_str: &str) -> Result<(u32, u32), SilicaError> {
        let tilde_index = chunk_str
            .find('~')
            .ok_or(SilicaError::CorruptedFormat)?;
        let col = chunk_str[..tilde_index]
            .parse::<u32>()
            .map_err(|_| SilicaError::CorruptedFormat)?;
        let row = chunk_str[tilde_index + 1..]
            .parse::<u32>()
            .map_err(|_| SilicaError::CorruptedFormat)?;

        Ok((col, row))
    }

    /// Split a chunk's path inside its layer directory, `<col>~<row>.lz4` or
    /// `<col>~<row>.chunk`, into its tile coordinates and whether it is LZ4.
    fn parse_chunk_path(relative: &str) -> Result<(u32, u32, bool), SilicaError> {
        let (stem, is_lz4) = if let Some(stem) = relative.strip_suffix(".lz4") {
            (stem, true)
        } else if let Some(stem) = relative.strip_suffix(".chunk") {
            (stem, false)
        } else {
            return Err(SilicaError::InvalidChunkPath(relative.to_owned()));
        };
        if stem.contains('/') {
            return Err(SilicaError::InvalidChunkPath(relative.to_owned()));
        }
        let (col, row) = Self::parse_chunk_str(stem)?;
        Ok((col, row, is_lz4))
    }

    /// Decompress one tile to tightly packed RGBA8 pixels.
    ///
    /// Masks are stored as one grayscale channel and expanded to RGBA. The
    /// decompressed data must be exactly the size `extent` needs; a chunk
    /// that would decompress to more is rejected before it is written.
    fn decode_chunk(
        encoded: &[u8],
        extent: wgpu::Extent3d,
        is_mask: bool,
        is_lz4: bool,
    ) -> Result<Vec<u8>, SilicaError> {
        let pixel_count = (extent.width as usize)
            .checked_mul(extent.height as usize)
            .ok_or(SilicaError::CorruptedFormat)?;
        let data_len = pixel_count
            .checked_mul(Self::RGBA_CHANNEL_COUNT)
            .ok_or(SilicaError::CorruptedFormat)?;

        // RGBA = 4 channels of 8 bits each
        // Masks are grayscale = 1 channel of 8 bits
        let decompress_len = if is_mask { pixel_count } else { data_len };

        let data = if is_lz4 {
            let mut data = Vec::with_capacity(decompress_len);
            lz4::decompress(encoded, &mut data, decompress_len)?;
            data
        } else {
            let mut data = vec![0; decompress_len];
            let actual = lzokay::decompress::decompress(encoded, &mut data)?;
            data.truncate(actual);
            data
        };
        if data.len() != decompress_len {
            return Err(SilicaError::DecodedChunkLengthMismatch {
                expected: decompress_len,
                actual: data.len(),
            });
        }

        Ok(if is_mask {
            // Expand grayscale mask to RGBA by replicating the single channel into R, G, B and setting A to the same value
            let mut rgba = Vec::with_capacity(data_len);
            rgba.extend(data.into_iter().flat_map(|v| [v; Self::RGBA_CHANNEL_COUNT]));
            rgba
        } else {
            data
        })
    }

    pub(crate) fn load<R: ArchiveReader>(
        mut info: silica::SilicaLayer,
        params: &LoadParams<'_, R>,
        is_mask: bool,
    ) -> Result<SilicaLayer, SilicaError> {
        let chunks = params
            .file_names
            .par_iter()
            .filter_map(|path| {
                path.strip_prefix(info.uuid.as_str())
                    .and_then(|relative| relative.strip_prefix('/'))
                    .map(|relative| (path, relative))
            })
            .map(|(path, relative)| -> Result<SilicaChunk, SilicaError> {
                let mut archive = params.archive.clone();

                let (col, row, is_lz4) = Self::parse_chunk_path(relative)?;
                params.tiling.check_tile(col, row)?;
                let tile_extent = params.tiling.tile_extent(col, row);

                let mut chunk = archive.by_name(path)?;
                let declared_size = chunk.size();
                let buf = silica::limits::read_bounded(
                    &mut chunk,
                    declared_size,
                    "encoded tile chunk",
                    silica::limits::MAX_ENCODED_CHUNK_BYTES,
                )?;

                let data = Self::decode_chunk(&buf, tile_extent, is_mask, is_lz4)?;

                let atlas_index = NonZeroU32::new(params.allocate_chunk_id())
                    .ok_or(SilicaError::CorruptedFormat)?;
                // The atlas was sized from a count of the archive's tiles;
                // a document that loads one directory twice could exceed it.
                if u64::from(atlas_index.get()) >= params.tiling.atlas.capacity() {
                    return Err(SilicaError::ChunkUploadOutOfBounds);
                }

                let origin = params.tiling.atlas_origin(atlas_index.get());

                (params.upload)(TileUpload {
                    origin,
                    size: tile_extent,
                    data,
                })?;
                Ok(SilicaChunk {
                    col,
                    row,
                    atlas_index,
                })
            })
            .collect::<Result<Vec<SilicaChunk>, _>>()?;

        Ok(SilicaLayer {
            image: SilicaImageData { chunks },
            mask: info
                .mask
                .take()
                .map(|mask| Self::load(*mask, params, true).map(Box::new))
                .transpose()?,
            info,
            id: params.allocate_layer_id(),
        })
    }
}

mod lz4 {
    use std::fmt::Debug;
    use std::io;

    use lz4_flex::frame::Error;

    const BLOCK_MAGIC_COMPRESSED: [u8; 4] = [0x62, 0x76, 0x34, 0x31];
    const BLOCK_MAGIC_UNCOMPRESSED: [u8; 4] = [0x62, 0x76, 0x34, 0x2d];
    const BLOCK_MAGIC_END: [u8; 4] = [0x62, 0x76, 0x34, 0x24];

    #[derive(Debug)]
    pub(crate) enum BlockInfo {
        Compressed(u32, u32),
        Uncompressed(u32),
        EndMark,
    }

    impl BlockInfo {
        fn read_bytes<'b>(r: &mut &'b [u8]) -> io::Result<&'b [u8; 4]> {
            let Some((bytes, rest)) = r.split_first_chunk::<4>() else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Unexpected end of file",
                ));
            };
            *r = rest;
            Ok(bytes)
        }

        fn read_len(r: &[u8; 4]) -> io::Result<u32> {
            Ok(u32::from_le_bytes(*r))
        }

        pub(crate) fn read(mut r: &[u8]) -> Result<Self, Error> {
            match *Self::read_bytes(&mut r)? {
                BLOCK_MAGIC_COMPRESSED => {
                    // A compressed block header consists of the octets
                    // 0x62, 0x76, 0x34, and 0x31, followed by:

                    // the size in bytes of the decoded (plaintext) data
                    let decoded_len = Self::read_len(Self::read_bytes(&mut r)?)?;
                    // the size (in bytes) of the encoded data stored
                    let encoded_len = Self::read_len(Self::read_bytes(&mut r)?)?;
                    // both size fields as (possibly unaligned) 32-bit little-endian values

                    Ok(BlockInfo::Compressed(encoded_len, decoded_len))
                }
                BLOCK_MAGIC_UNCOMPRESSED => {
                    // An uncompressed block header consists of the octets
                    // 0x62, 0x76, 0x34, and 0x2d, followed by:

                    // the size in bytes of the decoded (plaintext) data
                    let decoded_len = Self::read_len(Self::read_bytes(&mut r)?)?;
                    // the size (in bytes) of the encoded data stored
                    let encoded_len = Self::read_len(Self::read_bytes(&mut r)?)?;

                    if decoded_len != encoded_len {
                        return Err(Error::BlockTooBig);
                    }

                    Ok(BlockInfo::Uncompressed(decoded_len))
                }
                BLOCK_MAGIC_END => Ok(BlockInfo::EndMark),
                _ => Err(Error::WrongMagicNumber),
            }
        }

        pub(crate) fn encoding_bytes(&self) -> usize {
            match self {
                BlockInfo::Compressed(_, _) | BlockInfo::Uncompressed(_) => 12,
                BlockInfo::EndMark => 4,
            }
        }
    }

    struct ChainDecoder<'a> {
        /// The underlying reader.
        src: &'a [u8],
        /// The decompressed bytes buffer. Bytes are decompressed from src to dst
        /// before being passed back to the caller.
        dst: &'a mut Vec<u8>,
        /// Decoding fails rather than let `dst` grow past this.
        max_len: usize,
    }

    impl<'a> ChainDecoder<'a> {
        /// Creates a new Decoder for the specified reader.
        fn new(src: &'a [u8], dst: &'a mut Vec<u8>, max_len: usize) -> ChainDecoder<'a> {
            ChainDecoder { src, dst, max_len }
        }

        /// Fail if appending `len` more bytes would exceed `max_len`.
        fn check_room(&self, len: usize) -> io::Result<()> {
            if self.dst.len().saturating_add(len) > self.max_len {
                return Err(Error::BlockTooBig.into());
            }
            Ok(())
        }

        fn read_raw<'b>(r: &mut &'b [u8], len: usize) -> io::Result<&'b [u8]> {
            let Some((src, rest)) = r.split_at_checked(len) else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Unexpected end of file",
                ));
            };
            *r = rest;
            Ok(src)
        }

        fn read_block(&mut self) -> io::Result<bool> {
            // Read and decompress block
            let block_info = BlockInfo::read(self.src)?;
            self.src = &self.src[block_info.encoding_bytes()..];

            match block_info {
                BlockInfo::Uncompressed(len) => {
                    let len = len as usize;
                    self.check_room(len)?;

                    let src = Self::read_raw(&mut self.src, len)?;

                    self.dst.extend_from_slice(src);
                }
                BlockInfo::Compressed(len, block_size) => {
                    let len = len as usize;
                    let block_size = block_size as usize;

                    if len > block_size {
                        return Err(Error::BlockTooBig.into());
                    }
                    self.check_room(block_size)?;

                    let src = Self::read_raw(&mut self.src, len)?;

                    // Independent blocks OR linked blocks with only prefix data
                    let dst_end = self.dst.len();
                    self.dst.resize(dst_end + block_size, 0);
                    let (prev, dst) = self.dst.split_at_mut(dst_end);
                    debug_assert_eq!(dst.len(), block_size);
                    let decomp_size = lz4_flex::block::decompress_into_with_dict(src, dst, prev)
                        .map_err(Error::DecompressionError)?;

                    if decomp_size != block_size {
                        return Err(Error::ContentLengthError {
                            expected: block_size as u64,
                            actual: decomp_size as u64,
                        }
                        .into());
                    }

                    debug_assert_eq!(block_size, decomp_size);
                }

                BlockInfo::EndMark => {
                    return Ok(false);
                }
            }

            Ok(true)
        }

        fn decode(mut self) -> io::Result<()> {
            loop {
                match self.read_block() {
                    Ok(false) => return Ok(()),
                    Ok(true) => continue,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    /// Decode a chain of LZ4 blocks from `src`, appending at most
    /// `max_len` bytes to `dst`.
    pub fn decompress(src: &[u8], dst: &mut Vec<u8>, max_len: usize) -> io::Result<()> {
        ChainDecoder::new(src, dst, max_len).decode()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK_COMPRESSED: &[u8; 4] = b"bv41";
    const BLOCK_UNCOMPRESSED: &[u8; 4] = b"bv4-";
    const BLOCK_END: &[u8; 4] = b"bv4$";

    fn extent(width: u32, height: u32) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        }
    }

    fn uncompressed_block(data: &[u8]) -> Vec<u8> {
        let len = (data.len() as u32).to_le_bytes();
        [&BLOCK_UNCOMPRESSED[..], &len, &len, data].concat()
    }

    fn compressed_block(data: &[u8]) -> Vec<u8> {
        let encoded = lz4_flex::block::compress(data);
        let decoded_len = (data.len() as u32).to_le_bytes();
        let encoded_len = (encoded.len() as u32).to_le_bytes();
        [&BLOCK_COMPRESSED[..], &decoded_len, &encoded_len, &encoded].concat()
    }

    #[test]
    fn lz4_tile_round_trips() {
        // Compressible, so the encoded block is smaller than the decoded one.
        let pixels = [[1, 2, 3, 4]; 4].concat();
        let chain = [compressed_block(&pixels), BLOCK_END.to_vec()].concat();
        let data = SilicaLayer::decode_chunk(&chain, extent(2, 2), false, true).unwrap();
        assert_eq!(data, pixels);
    }

    #[test]
    fn lz4_mask_expands_to_rgba() {
        let chain = [uncompressed_block(&[1, 2, 3, 4]), BLOCK_END.to_vec()].concat();
        let data = SilicaLayer::decode_chunk(&chain, extent(2, 2), true, true).unwrap();
        assert_eq!(data, [1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4]);
    }

    #[test]
    fn lz4_output_is_capped_at_tile_length() {
        // A compressed block that claims to decode to far more than a tile.
        let mut header = BLOCK_COMPRESSED.to_vec();
        header.extend_from_slice(&u32::MAX.to_le_bytes());
        header.extend_from_slice(&4u32.to_le_bytes());
        header.extend_from_slice(&[0; 4]);
        assert!(SilicaLayer::decode_chunk(&header, extent(2, 2), false, true).is_err());

        // Many small blocks that together overflow the tile.
        let block = compressed_block(&[0; 16]);
        let chain = [block.clone(), block, BLOCK_END.to_vec()].concat();
        assert!(SilicaLayer::decode_chunk(&chain, extent(2, 2), false, true).is_err());

        let chain = [uncompressed_block(&[0; 17]), BLOCK_END.to_vec()].concat();
        assert!(SilicaLayer::decode_chunk(&chain, extent(2, 2), false, true).is_err());
    }

    #[test]
    fn lz4_short_output_is_rejected() {
        let chain = [uncompressed_block(&[0; 8]), BLOCK_END.to_vec()].concat();
        assert!(matches!(
            SilicaLayer::decode_chunk(&chain, extent(2, 2), false, true),
            Err(SilicaError::DecodedChunkLengthMismatch {
                expected: 16,
                actual: 8
            })
        ));
    }

    #[test]
    fn lzo_length_is_checked_exactly() {
        // LZO1X: a first byte of 17 + n starts with n literals, then the
        // end-of-stream marker.
        let stream = [17 + 4, 9, 8, 7, 6, 0x11, 0, 0];
        let mask = SilicaLayer::decode_chunk(&stream, extent(2, 2), true, false).unwrap();
        assert_eq!(mask, [9, 9, 9, 9, 8, 8, 8, 8, 7, 7, 7, 7, 6, 6, 6, 6]);
        // The same 4 bytes are too short for an RGBA tile.
        assert!(matches!(
            SilicaLayer::decode_chunk(&stream, extent(2, 2), false, false),
            Err(SilicaError::DecodedChunkLengthMismatch {
                expected: 16,
                actual: 4
            })
        ));
        // And too long for a 1x1 mask.
        assert!(SilicaLayer::decode_chunk(&stream, extent(1, 1), true, false).is_err());
    }

    #[test]
    fn chunk_paths_must_be_tiles() {
        assert_eq!(
            SilicaLayer::parse_chunk_path("3~4.lz4").unwrap(),
            (3, 4, true)
        );
        assert_eq!(
            SilicaLayer::parse_chunk_path("0~0.chunk").unwrap(),
            (0, 0, false)
        );
        for bad in [
            "0~0.png",
            "0~0",
            "a/0~0.chunk",
            "0-0.chunk",
            "x~0.lz4",
            "~.lz4",
        ] {
            assert!(SilicaLayer::parse_chunk_path(bad).is_err(), "{bad}");
        }
    }
}
