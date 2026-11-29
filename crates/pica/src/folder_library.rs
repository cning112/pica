//! A folder posing as a photo library, so the library journey can be tried and
//! tested without a real one (`PICA_FAKE_LIBRARY`).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use pica_core::description;
use pica_core::library::Original;
use pica_core::metadata::read_exif_payload;
use pica_core::{
    DecodeTarget, DecodedFrame, DecoderRegistry, LibraryItem, PhotoLibrary, PicaError, Result,
};

pub struct FolderLibrary {
    folder: PathBuf,
    decoders: DecoderRegistry,
}

impl FolderLibrary {
    pub fn new(folder: PathBuf, decoders: DecoderRegistry) -> Self {
        Self { folder, decoders }
    }

    fn path(&self, item: &LibraryItem) -> PathBuf {
        self.folder.join(&item.name)
    }
}

impl PhotoLibrary for FolderLibrary {
    fn list(&self) -> Result<Vec<LibraryItem>> {
        let entries =
            std::fs::read_dir(&self.folder).map_err(|e| PicaError::io(&self.folder, e))?;
        let mut items: Vec<LibraryItem> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| self.decoders.supports(&entry.path()))
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                LibraryItem {
                    // Slashes, like a real library's identifiers.
                    id: format!("stand-in/{name}"),
                    name,
                }
            })
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    fn preview(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Option<DecodedFrame>> {
        self.decoders
            .decode_preview(&self.path(item).into(), cancel)
    }

    fn scaled(
        &self,
        item: &LibraryItem,
        target: DecodeTarget,
        cancel: &AtomicBool,
    ) -> Result<DecodedFrame> {
        self.decoders
            .decode_scaled(&self.path(item).into(), target, cancel)
    }

    fn original(&self, item: &LibraryItem, cancel: &AtomicBool) -> Result<Original> {
        let path = self.path(item);
        Ok(Original {
            frame: self.decoders.decode_full(&path.as_path().into(), cancel)?,
            exif: read_exif_payload(&path)?,
            description: description::from_jpeg_file(&path)?,
            file_stem: path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_pictures_in_order_and_decodes_them() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.png", "a.png"] {
            image::RgbaImage::new(6, 3)
                .save(dir.path().join(name))
                .unwrap();
        }
        std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        let library = FolderLibrary::new(dir.path().into(), DecoderRegistry::new_default());

        let items = library.list().unwrap();

        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "a.png");
        let original = library.original(&items[0], &false.into()).unwrap();
        assert_eq!(
            (original.frame.width, original.file_stem.as_str()),
            (6, "a")
        );
    }
}
