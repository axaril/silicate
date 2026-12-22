//! Checks that decoding untrusted archives returns errors instead of
//! panicking or allocating whatever the file asks for. Needs no GPU:
//! decoding runs with default device limits and discards the tiles.

use silica_gpu::{ProcreateFileDecoder, TileUpload, error::SilicaError};
use std::{
    io::{Cursor, Write},
    path::PathBuf,
    sync::Mutex,
};

fn demo_file(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../demo_files")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn decode(bytes: &[u8]) -> Result<usize, SilicaError> {
    let decoder = ProcreateFileDecoder::new(Cursor::new(bytes), &wgpu::Limits::default())?;
    let tiles = Mutex::new(0);
    decoder.decode(Cursor::new(bytes), &|_: TileUpload| {
        *tiles.lock().unwrap() += 1;
        Ok(())
    })?;
    Ok(tiles.into_inner().unwrap())
}

/// Rewrite the uncompressed size that the central directory declares for
/// `name`, leaving the data itself unchanged.
fn patch_declared_size(zip: &mut [u8], name: &str, size: u32) {
    const CENTRAL_HEADER: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    let mut i = 0;
    while i + 46 <= zip.len() {
        if zip[i..i + 4] == CENTRAL_HEADER {
            let name_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
            if &zip[i + 46..i + 46 + name_len] == name.as_bytes() {
                zip[i + 24..i + 28].copy_from_slice(&size.to_le_bytes());
                return;
            }
        }
        i += 1;
    }
    panic!("{name} not in central directory");
}

fn first_tile_name(bytes: &[u8]) -> String {
    let archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    archive
        .file_names()
        .map(Result::unwrap)
        .find(|name| name.ends_with(".chunk") || name.ends_with(".lz4"))
        .expect("demo file has tiles")
        .into_owned()
}

fn is_limit_error(error: &SilicaError, expected: &str) -> bool {
    matches!(
        error,
        SilicaError::Silica(silica::error::SilicaError::ResourceLimitExceeded { resource, .. })
            if *resource == expected
    )
}

#[test]
fn demo_files_decode() {
    for name in [
        "Mask_Test_File.procreate",
        "reference.procreate",
        "Reference_Blend_File.procreate",
        "Reference_Blend_File 2.procreate",
        "Reference_Blend_File 3.procreate",
    ] {
        let tiles = decode(&demo_file(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(tiles > 0, "{name}");
    }
}

/// Large real-world files that aren't committed. Run with
/// `cargo test --release -p silica-gpu --test limits -- --ignored`.
#[test]
#[ignore = "needs large untracked files in demo_files/"]
fn large_demo_files_decode() {
    for name in [
        "Aligrax.procreate",
        "Finished.procreate",
        "Gyllandor_2_Red.procreate",
    ] {
        let tiles = decode(&demo_file(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(tiles > 0, "{name}");
    }
}

#[test]
fn oversized_document_archive_is_rejected() {
    let mut bytes = demo_file("reference.procreate");
    patch_declared_size(&mut bytes, "Document.archive", u32::MAX);
    let error = decode(&bytes).unwrap_err();
    assert!(is_limit_error(&error, "Document.archive"), "{error}");
}

#[test]
fn oversized_tile_chunk_is_rejected() {
    let mut bytes = demo_file("reference.procreate");
    let tile = first_tile_name(&bytes);
    patch_declared_size(&mut bytes, &tile, u32::MAX);
    let error = decode(&bytes).unwrap_err();
    assert!(is_limit_error(&error, "encoded tile chunk"), "{error}");
}

/// Build a `.procreate`-shaped zip from a demo file's `Document.archive` plus
/// the given extra entries.
fn with_extra_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let source = demo_file("reference.procreate");
    let mut source = zip::ZipArchive::new(std::io::Cursor::new(source)).unwrap();
    let mut out = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    out.raw_copy_file(source.by_name("Document.archive").unwrap())
        .unwrap();
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in entries {
        out.start_file(*name, options).unwrap();
        out.write_all(data).unwrap();
    }
    out.finish().unwrap().into_inner()
}

fn composite_uuid() -> String {
    let bytes = demo_file("reference.procreate");
    let decoder = ProcreateFileDecoder::new(Cursor::new(&bytes), &wgpu::Limits::default()).unwrap();
    // Decoding with no tiles in the archive still yields the layer tree.
    let file = decoder
        .decode(Cursor::new(with_extra_entries(&[])), &|_| Ok(()))
        .unwrap();
    file.composite.as_ref().unwrap().uuid.clone()
}

#[test]
fn tile_outside_canvas_is_rejected() {
    let uuid = composite_uuid();
    let name = format!("{uuid}/100000~0.lz4");
    let error = decode(&with_extra_entries(&[(&name, b"")])).unwrap_err();
    assert!(
        matches!(
            error,
            SilicaError::ChunkCoordinateOutOfBounds { col: 100000, .. }
        ),
        "{error}"
    );
}

#[test]
fn unknown_file_in_layer_directory_is_rejected() {
    let uuid = composite_uuid();
    let name = format!("{uuid}/0~0.png");
    let error = decode(&with_extra_entries(&[(&name, b"")])).unwrap_err();
    assert!(matches!(error, SilicaError::InvalidChunkPath(_)), "{error}");
}

#[test]
fn corrupt_composite_is_an_error() {
    let uuid = composite_uuid();
    let name = format!("{uuid}/0~0.lz4");
    let error = decode(&with_extra_entries(&[(&name, b"not lz4")])).unwrap_err();
    assert!(matches!(error, SilicaError::Io(_)), "{error}");
}

#[test]
fn upload_errors_stop_decoding() {
    let bytes = demo_file("reference.procreate");
    let decoder = ProcreateFileDecoder::new(Cursor::new(&bytes), &wgpu::Limits::default()).unwrap();
    let result = decoder.decode(Cursor::new(&bytes), &|_| Err(SilicaError::UploadAborted));
    assert!(matches!(result, Err(SilicaError::UploadAborted)));
}
