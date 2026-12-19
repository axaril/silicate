use std::io::{Read, Seek};

use windows::core::*;
use windows::Win32::{Foundation::*, Graphics::Gdi};

use crate::guards::HBitmapGuard;
use crate::logging::log_message;

/// Calculate new dimensions that preserve aspect ratio while constraining
/// the maximum source dimension to the smallest target dimension
fn calculate_aspect_preserving_dimensions(
    src_width: u32,
    src_height: u32,
    target_width: u32,
    target_height: u32,
) -> (u32, u32) {
    // Find the smallest target dimension
    let min_target_dimension = target_width.min(target_height);

    // Calculate the scaling factor based on the largest source dimension
    let max_src_dimension = src_width.max(src_height);
    let scale_factor = min_target_dimension as f64 / max_src_dimension as f64;

    // Apply the scaling factor to both dimensions
    let new_width = (src_width as f64 * scale_factor).round() as u32;
    let new_height = (src_height as f64 * scale_factor).round() as u32;

    // Ensure we don't have zero dimensions
    let new_width = new_width.max(1);
    let new_height = new_height.max(1);

    (new_width, new_height)
}

/// Largest `QuickLook/Thumbnail.png` we accept, in compressed PNG bytes.
const MAX_THUMBNAIL_PNG_BYTES: u64 = 64 * 1024 * 1024;
/// Largest width or height of the decoded thumbnail PNG.
const MAX_DECODED_DIMENSION: u32 = 16_384;
/// Largest allocation the PNG decoder may make.
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
/// Largest thumbnail edge we render. Explorer asks for at most 2560.
pub const MAX_THUMBNAIL_EDGE: u32 = 2560;

const ERROR_FILE_TOO_LARGE: WIN32_ERROR = WIN32_ERROR(223u32);

fn too_large_error(limit: u64) -> Error {
    log_message(&format!(
        "extract_procreate_thumbnail: Error - Thumbnail larger than {} bytes",
        limit
    ));
    Error::from(HRESULT::from_win32(ERROR_FILE_TOO_LARGE.0))
}

/// Reads at most `limit` bytes from `reader`, failing if there are more.
/// Does not trust any size the archive declares.
fn read_capped(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|e| Error::new(E_FAIL, format!("Failed to read thumbnail PNG: {}", e)))?;
    if data.len() as u64 > limit {
        return Err(too_large_error(limit));
    }
    Ok(data)
}

fn extract_thumbnail_bytes_capped(procreate_data: impl Read + Seek, limit: u64) -> Result<Vec<u8>> {
    // Open the ZIP archive
    let mut archive = zip::ZipArchive::new(procreate_data)
        .map_err(|e| Error::new(E_FAIL, format!("Failed to open procreate archive: {}", e)))?;

    // Find and extract the QuickLook/Thumbnail.png file
    let thumbnail_file = archive.by_name("QuickLook/Thumbnail.png").map_err(|e| {
        Error::new(
            E_FAIL,
            format!("Failed to find QuickLook/Thumbnail.png: {}", e),
        )
    })?;

    // Cheap early reject; read_capped enforces the limit on what is actually read.
    if thumbnail_file.size() > limit {
        return Err(too_large_error(limit));
    }

    read_capped(thumbnail_file, limit)
}

pub fn extract_procreate_thumbnail_bytes(procreate_data: impl Read + Seek) -> Result<Vec<u8>> {
    extract_thumbnail_bytes_capped(procreate_data, MAX_THUMBNAIL_PNG_BYTES)
}

fn decode_png_limited(png_data: &[u8]) -> Result<image::DynamicImage> {
    let mut reader: image::ImageReader<std::io::Cursor<&[u8]>> =
        image::ImageReader::with_format(std::io::Cursor::new(png_data), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODED_DIMENSION);
    limits.max_image_height = Some(MAX_DECODED_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|e| Error::new(E_FAIL, format!("Failed to decode PNG: {}", e)))
}

fn extract_procreate_thumbnail(png_data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    log_message(&format!(
        "extract_procreate_thumbnail: Extracting thumbnail to {}x{} pixels",
        width, height
    ));

    if width == 0 || height == 0 || width > MAX_THUMBNAIL_EDGE || height > MAX_THUMBNAIL_EDGE {
        return Err(Error::new(
            E_INVALIDARG,
            format!("Invalid thumbnail size {}x{}", width, height),
        ));
    }

    // Decode the PNG image with explicit size and allocation limits
    let img = decode_png_limited(png_data)?;

    // Calculate dimensions to preserve aspect ratio
    // Constrain the max source dimension to the smallest target dimension
    let (new_width, new_height) =
        calculate_aspect_preserving_dimensions(img.width(), img.height(), width, height);

    // Shrink large sources cheaply first so Lanczos3 runs on a small image.
    // Stop at 2x the target to keep Lanczos3 quality.
    let img = if img.width() > new_width.saturating_mul(2)
        || img.height() > new_height.saturating_mul(2)
    {
        img.thumbnail(new_width.saturating_mul(2), new_height.saturating_mul(2))
    } else {
        img
    };

    // Resize the image preserving aspect ratio
    let resized_img = img.resize(new_width, new_height, image::imageops::FilterType::Lanczos3);

    // Create a new image with the target dimensions and center the resized image
    let mut final_img = image::RgbaImage::new(width, height);

    // Fill with transparent background (or you could use a solid color)
    for pixel in final_img.pixels_mut() {
        *pixel = image::Rgba([0, 0, 0, 0]); // Transparent black
    }

    // Calculate position to center the resized image
    let x_offset = (width - new_width) / 2;
    let y_offset = (height - new_height) / 2;

    // Overlay the resized image onto the final image
    image::imageops::overlay(
        &mut final_img,
        &resized_img.to_rgba8(),
        x_offset.into(),
        y_offset.into(),
    );

    // Convert RGBA to BGRA for Windows compatibility
    let mut pixels = final_img.into_raw();
    for chunk in pixels.as_chunks_mut::<4>().0 {
        chunk.swap(0, 2); // Swap R and B channels
    }

    log_message(&format!(
        "extract_procreate_thumbnail: Successfully extracted and resized {} bytes",
        pixels.len()
    ));
    Ok(pixels)
}

/// Renders .procreate file to HBITMAP by extracting the embedded thumbnail
pub fn render_procreate_to_hbitmap(
    pixel_data: &[u8],
    requested_width: u32,
    requested_height: u32,
) -> Result<Gdi::HBITMAP> {
    log_message(&format!(
        "render_procreate_to_hbitmap: Starting render for {}x{} size, {} bytes of data",
        requested_width,
        requested_height,
        pixel_data.len()
    ));

    let pixel_data = extract_procreate_thumbnail(pixel_data, requested_width, requested_height)?;

    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<Gdi::HBITMAP> {
            log_message("render_procreate_to_hbitmap: Creating GDI HBITMAP from pixel data");

            // Create the final GDI HBITMAP
            let bmi = Gdi::BITMAPINFO {
                bmiHeader: Gdi::BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<Gdi::BITMAPINFOHEADER>() as u32,
                    biWidth: requested_width as i32,
                    biHeight: -(requested_height as i32), // Negative for top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: Gdi::BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut dib_data: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbitmap_handle: Gdi::HBITMAP = unsafe {
                Gdi::CreateDIBSection(None, &bmi, Gdi::DIB_RGB_COLORS, &mut dib_data, None, 0)
            }?;
            let hbitmap_guard = HBitmapGuard::new(hbitmap_handle);

            // Copy pixels from extracted thumbnail to the GDI HBITMAP buffer
            if !dib_data.is_null() {
                let dest_data: &mut [u8] = unsafe {
                    std::slice::from_raw_parts_mut(
                        dib_data.cast::<u8>(),
                        (requested_width * requested_height * 4) as usize,
                    )
                };

                // Direct copy since both buffers have the same stride (width * 4 bytes per pixel)
                dest_data.copy_from_slice(&pixel_data);
            }

            log_message("render_procreate_to_hbitmap: Successfully created HBITMAP");
            Ok(hbitmap_guard.release())
        }));

    match result {
        Ok(res) => res,
        Err(_) => {
            log_message("render_procreate_to_hbitmap: Panic occurred during rendering");
            Err(Error::new(
                E_FAIL,
                "Panic occurred during procreate rendering",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn zip_with_file(name: &str, data: &[u8]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap().into_inner()
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([10, 20, 30, 255]));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn read_capped_accepts_data_at_limit() {
        let data = read_capped(&[1u8; 16][..], 16).unwrap();
        assert_eq!(data.len(), 16);
    }

    #[test]
    fn read_capped_rejects_data_over_limit() {
        let err = read_capped(&[1u8; 17][..], 16).unwrap_err();
        assert_eq!(err.code(), HRESULT::from_win32(ERROR_FILE_TOO_LARGE.0));
    }

    #[test]
    fn rejects_oversized_thumbnail_entry() {
        let archive = zip_with_file("QuickLook/Thumbnail.png", &[0u8; 1024]);
        let err = extract_thumbnail_bytes_capped(Cursor::new(archive), 1023).unwrap_err();
        assert_eq!(err.code(), HRESULT::from_win32(ERROR_FILE_TOO_LARGE.0));
    }

    #[test]
    fn extracts_thumbnail_entry() {
        let bytes = png(4, 4);
        let archive = zip_with_file("QuickLook/Thumbnail.png", &bytes);
        let extracted = extract_procreate_thumbnail_bytes(Cursor::new(archive)).unwrap();
        assert_eq!(extracted, bytes);
    }

    #[test]
    fn missing_thumbnail_is_an_error() {
        let archive = zip_with_file("Document.archive", b"bplist00");
        assert!(extract_procreate_thumbnail_bytes(Cursor::new(archive)).is_err());
    }

    #[test]
    fn rejects_png_wider_than_decode_limit() {
        // A 1-pixel-high PNG just over the width limit stays small on disk.
        let bytes = png(MAX_DECODED_DIMENSION + 1, 1);
        assert!(decode_png_limited(&bytes).is_err());
    }

    #[test]
    fn rejects_invalid_png() {
        assert!(extract_procreate_thumbnail(b"not a png", 64, 64).is_err());
    }

    #[test]
    fn rejects_zero_and_oversized_target() {
        let bytes = png(8, 8);
        assert!(extract_procreate_thumbnail(&bytes, 0, 64).is_err());
        assert!(extract_procreate_thumbnail(&bytes, 64, 0).is_err());
        assert!(extract_procreate_thumbnail(&bytes, MAX_THUMBNAIL_EDGE + 1, 64).is_err());
    }

    #[test]
    fn shrinks_large_source_to_target_bgra() {
        let bytes = png(2000, 1000);
        let pixels = extract_procreate_thumbnail(&bytes, 100, 100).unwrap();
        assert_eq!(pixels.len(), 100 * 100 * 4);
        // Centre pixel comes from the image, converted RGBA -> BGRA.
        let centre = (50 * 100 + 50) * 4;
        assert_eq!(&pixels[centre..centre + 4], &[30, 20, 10, 255]);
        // Top row lies in the letterbox and stays transparent.
        assert_eq!(&pixels[0..4], &[0, 0, 0, 0]);
    }
}
