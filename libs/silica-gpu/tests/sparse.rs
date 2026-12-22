//! Checks that loading only the needed parts of an archive decodes to exactly
//! the same tiles as loading all of it.

use silica_gpu::{
    ArchiveReader, ProcreateFileDecoder, TileUpload,
    sparse::{self, SparseFile},
};
use std::{
    collections::hash_map::DefaultHasher,
    fs::File,
    hash::{Hash, Hasher},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    pin::pin,
    sync::Mutex,
    task::{Context, Poll, Waker},
};

fn demo_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../demo_files")
        .join(name)
}

/// Load from a synchronous source, whose reads never have to wait.
fn fetch(source: impl Read + Seek) -> Result<SparseFile, sparse::Error> {
    let source = Mutex::new(source);
    let len = source.lock().unwrap().seek(SeekFrom::End(0))?;
    let future = pin!(SparseFile::fetch(len, async |range| {
        let mut source = source.lock().unwrap();
        source.seek(SeekFrom::Start(range.start))?;
        let mut data = vec![0; (range.end - range.start) as usize];
        source.read_exact(&mut data)?;
        Ok(data)
    }));
    match future.poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => unreachable!("reads never wait"),
    }
}

/// Hashes of every decoded tile, in an order that doesn't depend on threads.
fn tile_hashes(reader: impl ArchiveReader) -> Vec<u64> {
    let decoder = ProcreateFileDecoder::new(reader.clone(), &wgpu::Limits::default()).unwrap();
    let hashes = Mutex::new(Vec::new());
    decoder
        .decode(reader, &|tile: TileUpload| {
            let mut hasher = DefaultHasher::new();
            tile.data.hash(&mut hasher);
            hashes.lock().unwrap().push(hasher.finish());
            Ok(())
        })
        .unwrap();
    let mut hashes = hashes.into_inner().unwrap();
    hashes.sort_unstable();
    hashes
}

fn check(name: &str) -> SparseFile {
    let sparse = fetch(File::open(demo_path(name)).unwrap()).unwrap();
    println!("{name}: {} of {}", sparse.loaded_bytes(), sparse.file_len());
    let whole = std::fs::read(demo_path(name)).unwrap();
    let expected = tile_hashes(Cursor::new(&whole[..]));
    assert!(!expected.is_empty(), "{name}");
    assert!(tile_hashes(sparse.reader()) == expected, "{name}");
    sparse
}

#[test]
fn sparse_file_decodes_the_same_tiles() {
    for name in [
        "Mask_Test_File.procreate",
        "reference.procreate",
        "Reference_Blend_File.procreate",
        "Reference_Blend_File 2.procreate",
        "Reference_Blend_File 3.procreate",
    ] {
        check(name);
    }
}

#[test]
fn video_is_not_loaded() {
    // 13 of this file's 17 MB are video.
    let sparse = check("reference.procreate");
    assert!(sparse.loaded_bytes() < sparse.file_len() / 3);
}

/// Large real-world files that aren't committed. Run with
/// `cargo test --release -p silica-gpu --test sparse -- --ignored --nocapture`.
#[test]
#[ignore = "needs large untracked files in demo_files/"]
fn large_sparse_files_decode_the_same_tiles() {
    for name in [
        "Aligrax.procreate",
        "Finished.procreate",
        "Gyllandor_2_Red.procreate",
    ] {
        check(name);
    }
}

/// The index of an archive with many entries starts before the first read.
#[test]
fn large_index_is_loaded() {
    let source = std::fs::read(demo_path("Mask_Test_File.procreate")).unwrap();
    let mut out = zip::ZipWriter::new_append(Cursor::new(source.clone())).unwrap();
    for i in 0..30_000 {
        out.start_file(
            format!("unused/{i}"),
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        out.write_all(b"x").unwrap();
    }
    let padded = out.finish().unwrap().into_inner();
    let sparse = fetch(Cursor::new(&padded)).unwrap();
    assert!(tile_hashes(sparse.reader()) == tile_hashes(Cursor::new(&source[..])));
}

#[test]
fn bad_files_are_errors() {
    assert!(fetch(Cursor::new(b"")).is_err());
    assert!(fetch(Cursor::new(b"not a zip")).is_err());
    assert!(fetch(Cursor::new(vec![0; 1024 * 1024])).is_err());

    let mut truncated = std::fs::read(demo_path("reference.procreate")).unwrap();
    truncated.truncate(truncated.len() / 2);
    assert!(fetch(Cursor::new(truncated)).is_err());
}
