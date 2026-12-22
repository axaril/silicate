use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};
use std::time::Duration;

use zip::ZipArchive;

use crate::{
    data::{ColorProfile, Flipped, Orientation, le_array},
    error::SilicaError,
    limits,
    ns_archive::{NsArchive, NsObjects, Size},
    types::{hierarchy::SilicaHierarchy, layer::SilicaLayer},
};

#[derive(Debug, Clone, PartialEq)]
pub struct ProcreateFile {
    pub author_name: Option<String>,
    pub background_hidden: bool,
    pub background_color: [f32; 4],
    //     backgroundColorHSBA: Data? (same color as backgroundColor, in HSBA)
    //     closedCleanlyKey:Bool?
    /// Color profile the pixel data is stored in.
    pub color_profile: Option<ColorProfile>,
    /// Canvas resolution in dots per inch (`SilicaDocumentArchiveDPIKey`).
    pub dpi: Option<f32>,
    //     animation: ValkyrieDocumentAnimation?
    // //  public var drawingguide
    //     faceBackgroundHidden:Bool?
    //     featureSet:Int?
    pub flipped: Flipped,
    //     mask:SilicaLayer? (document-level mask, LayerKind::DocumentMask)
    pub name: Option<String>,
    pub orientation: Orientation,
    //     primaryItem:Any?
    // //  skipping a bunch of reference window related stuff here
    //     selectedLayer:Any?
    //     selectedSamplerLayer:SilicaLayer?
    //     SilicaDocumentArchiveUnitKey:Int?
    /// Total time spent working on the document (`SilicaDocumentTrackedTimeKey`).
    pub tracked_time: Option<Duration>,
    //     SilicaDocumentVideoPurgedKey:Bool?
    //     SilicaDocumentVideoSegmentInfoKey:VideoSegmentInfo? // not finished
    //     solo: SilicaLayer?
    pub stroke_count: usize,
    //     userSavedSelectionMasks: [Any]?
    /// Document archive format version. Observed values: 1, 2.
    pub version: Option<u64>,
    //     videoEnabled: Bool? = true
    //     videoQualityKey: String?
    //     videoResolutionKey: String?
    //     videoDuration: String? = "Calculating..."
    pub tile_size: u32,

    pub size: Size<u32>,

    pub layers: Vec<SilicaHierarchy>,
    pub composite: Option<SilicaLayer>,
}

impl ProcreateFile {
    /// Parse the document metadata and layer tree of a `.procreate` archive.
    ///
    /// Reads only `Document.archive`; no tiles are decoded and no GPU is
    /// needed. Fails if the archive or its document exceeds the caps in
    /// [`limits`].
    pub fn open(bytes: &[u8]) -> Result<Self, SilicaError> {
        limits::check_archive_size(bytes.len() as u64)?;
        Self::from_archive(&mut ZipArchive::new(Cursor::new(bytes))?)
    }

    /// Like [`ProcreateFile::open`], for a zip archive that is already open.
    ///
    /// Callers should check the archive's total size with
    /// [`limits::check_archive_size`] themselves.
    pub fn from_archive<R: Read + Seek>(archive: &mut ZipArchive<R>) -> Result<Self, SilicaError> {
        let mut document = archive.by_name("Document.archive")?;
        let declared_size = document.size();
        let bytes = limits::read_bounded(
            &mut document,
            declared_size,
            "Document.archive",
            limits::MAX_DOCUMENT_ARCHIVE_BYTES,
        )?;
        Self::from_ns(&NsArchive::from_reader(Cursor::new(bytes))?)
    }

    /// Archive directories holding the tiles of every layer, mask and the
    /// composite. The rest of the archive isn't needed to decode the image.
    pub fn tile_directories(&self) -> HashSet<&str> {
        fn collect<'a>(layers: &'a [SilicaHierarchy], uuids: &mut HashSet<&'a str>) {
            for layer in layers {
                match layer {
                    SilicaHierarchy::Layer(layer) => {
                        uuids.insert(layer.uuid.as_str());
                        if let Some(mask) = &layer.mask {
                            uuids.insert(mask.uuid.as_str());
                        }
                    }
                    SilicaHierarchy::Group(group) => collect(&group.children, uuids),
                }
            }
        }

        let mut uuids = HashSet::new();
        collect(&self.layers, &mut uuids);
        uuids.extend(self.composite.as_ref().map(|layer| layer.uuid.as_str()));
        uuids
    }

    pub fn from_ns(nka: &NsArchive) -> Result<Self, SilicaError> {
        let refs = nka.bind(nka.root()?);

        let size = refs.resolve::<Size<u32>>("size")?;
        let tile_size = refs.resolve::<u32>("tileSize")?;

        let layers = refs
            .resolve::<NsObjects<SilicaHierarchy>>("unwrappedLayers")?
            .objects;

        Ok(Self {
            author_name: refs.resolve::<Option<String>>("authorName")?,
            background_hidden: refs.resolve::<bool>("backgroundHidden")?,
            stroke_count: refs.resolve::<usize>("strokeCount")?,
            background_color: le_array::<f32, 4, 4>(
                refs.resolve::<&[u8]>("backgroundColor")?,
                "backgroundColor",
            )?,
            color_profile: refs.resolve_opt::<ColorProfile>("colorProfile"),
            dpi: refs
                .resolve_opt::<f32>("SilicaDocumentArchiveDPIKey")
                .filter(|dpi| dpi.is_finite() && *dpi > 0.0),
            name: refs.resolve::<Option<String>>("name")?,
            orientation: refs.resolve::<Orientation>("orientation")?,
            flipped: Flipped {
                horizontally: refs.resolve::<bool>("flippedHorizontally")?,
                vertically: refs.resolve::<bool>("flippedVertically")?,
            },
            tracked_time: refs
                .resolve_opt::<f64>("SilicaDocumentTrackedTimeKey")
                .and_then(|secs| Duration::try_from_secs_f64(secs).ok()),
            version: refs.resolve_opt::<u64>("version"),
            tile_size,
            composite: Some(refs.resolve::<SilicaLayer>("composite")?),
            layers,
            size,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plist::{Dictionary, Uid, Value};
    use std::io::Write;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn zip_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, data) in entries {
            archive.start_file(*name, options).unwrap();
            archive.write_all(data).unwrap();
        }
        archive.finish().unwrap().into_inner()
    }

    /// A binary `NSKeyedArchiver` plist holding the smallest document
    /// [`ProcreateFile::from_ns`] accepts: no layers, only a composite.
    fn minimal_document() -> Vec<u8> {
        let mut composite = Dictionary::new();
        composite.insert("UUID".into(), Value::String("composite-uuid".into()));
        composite.insert("blend".into(), Value::Integer(0_u64.into()));
        composite.insert("clipped".into(), Value::Boolean(false));
        composite.insert("hidden".into(), Value::Boolean(false));
        composite.insert("opacity".into(), Value::Real(1.0));
        composite.insert("name".into(), Value::String("Composite".into()));
        composite.insert("version".into(), Value::Integer(1_u64.into()));

        let mut layers = Dictionary::new();
        layers.insert("NS.objects".into(), Value::Array(Vec::new()));

        let background_color = [0.1_f32, 0.2, 0.3, 1.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();

        let mut root = Dictionary::new();
        root.insert("authorName".into(), Value::String("Fixture author".into()));
        root.insert("backgroundHidden".into(), Value::Boolean(false));
        root.insert("backgroundColor".into(), Value::Data(background_color));
        root.insert("composite".into(), Value::Dictionary(composite));
        root.insert("flippedHorizontally".into(), Value::Boolean(true));
        root.insert("flippedVertically".into(), Value::Boolean(false));
        root.insert("name".into(), Value::String("Fixture".into()));
        root.insert("orientation".into(), Value::Integer(4_u64.into()));
        root.insert("size".into(), Value::String("{2048, 1536}".into()));
        root.insert("strokeCount".into(), Value::Integer(42_u64.into()));
        root.insert("tileSize".into(), Value::Integer(256_u64.into()));
        root.insert("unwrappedLayers".into(), Value::Dictionary(layers));

        let mut top = Dictionary::new();
        top.insert("root".into(), Value::Uid(Uid::new(1)));

        let mut keyed_archive = Dictionary::new();
        keyed_archive.insert("$archiver".into(), Value::String("NSKeyedArchiver".into()));
        keyed_archive.insert(
            "$objects".into(),
            Value::Array(vec![Value::String("$null".into()), Value::Dictionary(root)]),
        );
        keyed_archive.insert("$top".into(), Value::Dictionary(top));
        keyed_archive.insert("$version".into(), Value::Integer(100_000_u64.into()));

        let mut document = Vec::new();
        Value::Dictionary(keyed_archive)
            .to_writer_binary(&mut document)
            .unwrap();
        document
    }

    #[test]
    fn opens_document_metadata_without_a_gpu() {
        let file = ProcreateFile::open(&zip_with(&[("Document.archive", &minimal_document())]))
            .unwrap();

        assert_eq!(file.name.as_deref(), Some("Fixture"));
        assert_eq!(file.author_name.as_deref(), Some("Fixture author"));
        assert_eq!(
            file.size,
            Size {
                width: 2048,
                height: 1536
            }
        );
        assert_eq!(file.tile_size, 256);
        assert_eq!(file.orientation, Orientation::Clockwise90);
        assert_eq!(
            file.flipped,
            Flipped {
                horizontally: true,
                vertically: false
            }
        );
        assert_eq!(file.stroke_count, 42);
        assert_eq!(file.background_color, [0.1, 0.2, 0.3, 1.0]);
        assert!(file.layers.is_empty());
        assert_eq!(
            file.composite.as_ref().and_then(|layer| layer.name.as_deref()),
            Some("Composite")
        );
    }

    #[test]
    fn missing_document_is_an_error() {
        let result = ProcreateFile::open(&zip_with(&[("Thumbnail.png", b"")]));
        assert!(matches!(result, Err(SilicaError::Zip(_))), "{result:?}");
    }

    #[test]
    fn non_zip_is_an_error() {
        let result = ProcreateFile::open(b"not a zip");
        assert!(matches!(result, Err(SilicaError::Zip(_))), "{result:?}");
    }
}
