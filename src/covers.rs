//! Cover images and thumbnails. Generated images (PDF covers and thumbnails) are
//! cached in DATA_DIR/cache, keyed by the book's path, size, mtime and cover source.

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::library::{Book, Snapshot};
use crate::metadata::{self, CoverSource};
use crate::store::Store;

pub const THUMB_WIDTH: u32 = 320;
pub const THUMB_HEIGHT: u32 = 480;

// One bounded source per book, shared by all card sizes (including HiDPI).
// The regular OPDS thumbnail and older mirror clients still expect 320x480.
pub(crate) const CARD_WIDTH: u32 = 384;
pub(crate) const CARD_HEIGHT: u32 = 576;
pub(crate) const CARD_CACHE: &str = "card2.jpg";

fn cache_key(book: &Book) -> String {
    let mut hash = Sha256::new();
    hash.update(format!(
        "{}\0{}\0{}\0{:?}",
        book.path,
        book.size,
        book.modified.timestamp(),
        book.meta.cover
    ));
    hash.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Changes whenever the cover changes; added to cover URLs so browsers and
/// readers do not keep showing a cached old cover.
pub fn version(book: &Book) -> String {
    cache_key(book)[..12].to_string()
}

/// Strong validator for HTTP caching of a book's cover and thumbnail.
pub fn etag(book: &Book) -> String {
    format!("\"{}\"", cache_key(book))
}

fn cached(path: &Path, generate: impl FnOnce() -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if let Ok(data) = std::fs::read(path) {
        return Some(data);
    }
    let data = generate()?;
    let write = || -> std::io::Result<()> {
        std::fs::create_dir_all(path.parent().expect("cache files have a parent"))?;
        // Its own temporary file: two requests for the same cover at once must not write into one
        let tmp = path.with_extension(format!("tmp-{:016x}", rand::random::<u64>()));
        let result = std::fs::write(&tmp, &data).and_then(|()| std::fs::rename(&tmp, path));
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    };
    if let Err(err) = write() {
        tracing::debug!("cannot cache {}: {err}", path.display());
    }
    Some(data)
}

fn pdf_cover_path(store: &Store, book: &Book) -> PathBuf {
    store
        .cache_dir()
        .join("covers")
        .join(format!("{}.jpg", cache_key(book)))
}

fn thumb_path(store: &Store, book: &Book) -> PathBuf {
    store
        .cache_dir()
        .join("thumbs")
        .join(format!("{}.jpg", cache_key(book)))
}

/// Full size cover and its MIME type.
pub fn cover(store: &Store, book: &Book, file: &Path) -> Option<(Vec<u8>, String)> {
    let source = book.meta.cover.as_ref()?;
    let data = match source {
        CoverSource::Custom { file, .. } => std::fs::read(store.covers_dir().join(file)).ok(),
        CoverSource::Pdf => cached(&pdf_cover_path(store, book), || metadata::read_cover(file, source)),
        _ => metadata::read_cover(file, source),
    }?;
    Some((data, source.mime().to_string()))
}

/// JPEG thumbnail that fits in [`THUMB_WIDTH`]x[`THUMB_HEIGHT`].
pub fn thumbnail(store: &Store, book: &Book, file: &Path) -> Option<(Vec<u8>, String)> {
    let mut original = None;
    let thumb = cached(&thumb_path(store, book), || {
        let (data, mime) = cover(store, book, file)?;
        match resize(&data) {
            Ok(thumb) => Some(thumb),
            Err(err) => {
                tracing::debug!("cannot make thumbnail of {}: {err}", book.path);
                original = Some((data, mime));
                None
            }
        }
    });
    thumb.map(|t| (t, "image/jpeg".to_string())).or(original)
}

pub fn resize(data: &[u8]) -> Result<Vec<u8>, String> {
    let image = image::load_from_memory(data).map_err(|e| e.to_string())?;
    encode_thumb(image)
}

/// Keep the low-memory catalog from decoding large scans or serving the full
/// original as a fallback. A missing thumbnail does not affect the book itself.
pub(crate) fn catalog_thumbnail(store: &Store, book: &Book, file: &Path) -> Option<Vec<u8>> {
    let source = book.meta.cover.as_ref()?;
    let old = thumb_path(store, book);
    cached(&old.with_extension(CARD_CACHE), || catalog_render(store, file, source)).or_else(|| std::fs::read(old).ok())
}

pub(crate) fn catalog_render(store: &Store, file: &Path, source: &CoverSource) -> Option<Vec<u8>> {
    const MAX_INPUT: u64 = 6 * 1024 * 1024;
    let data = match source {
        CoverSource::ZipEntry { name, .. } => {
            let mut zip = metadata::open_zip(file).ok()?;
            if zip.by_name(name).ok()?.size() > MAX_INPUT {
                return None;
            }
            metadata::read_entry(&mut zip, name, MAX_INPUT).ok()?
        }
        CoverSource::Custom { file, .. } => {
            let path = store.covers_dir().join(file);
            if path.metadata().ok()?.len() > MAX_INPUT {
                return None;
            }
            std::fs::read(path).ok()?
        }
        _ => metadata::read_cover(file, source)?,
    };
    if data.len() as u64 > MAX_INPUT {
        return None;
    }
    decode_catalog_thumb(&data)
}

fn decode_catalog_thumb(data: &[u8]) -> Option<Vec<u8>> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(12 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let image = if image.width() > CARD_WIDTH || image.height() > CARD_HEIGHT {
        image.resize(CARD_WIDTH, CARD_HEIGHT, FilterType::Lanczos3)
    } else {
        image
    };
    jpeg(image, 92).ok()
}

fn encode_thumb(image: image::DynamicImage) -> Result<Vec<u8>, String> {
    jpeg(image.thumbnail(THUMB_WIDTH, THUMB_HEIGHT), 80)
}

fn jpeg(image: image::DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image
        .into_rgb8()
        .write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality))
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// WebKitGTK undersamples fine lettering when shrinking an image in CSS.
/// Resample to the card's physical pixels with the same centered crop as
/// object-fit: cover. Never upscale, or write per-window variants to disk.
pub(crate) fn card_jpeg(bytes: &[u8], size: Option<(u32, u32)>) -> Option<Vec<u8>> {
    let reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg);
    let (w, h) = reader.into_dimensions().ok()?;
    if w > CARD_WIDTH || h > CARD_HEIGHT {
        return None;
    }
    let (width, height) = match size {
        Some((width, height)) if width > 0 && height > 0 && width <= w && height <= h && (width, height) != (w, h) => {
            (width, height)
        }
        None if w > THUMB_WIDTH || h > THUMB_HEIGHT => (THUMB_WIDTH, THUMB_HEIGHT),
        _ => return None,
    };
    let image = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let resized = if size.is_some() {
        image.resize_to_fill(width, height, FilterType::Lanczos3)
    } else {
        image.resize(width, height, FilterType::Lanczos3)
    };
    jpeg(resized, 94).ok()
}

/// Moves the cached cover and thumbnail of a book to its new path, so they
/// are not made again (a PDF cover is slow to draw).
pub fn rename_cached(store: &Store, book: &Book, new_path: &str) {
    let mut moved = book.clone();
    moved.path = new_path.to_string();
    for (old, new) in [
        (pdf_cover_path(store, book), pdf_cover_path(store, &moved)),
        (thumb_path(store, book), thumb_path(store, &moved)),
    ] {
        if old.exists() {
            let _ = std::fs::rename(old, new);
        }
    }
}

/// Deletes cached images of books that changed or no longer exist.
pub fn prune(store: &Store, snapshot: &Snapshot) {
    // An empty library is more likely a share that is down than a library with no books: keep
    // the images, or they would all have to be made again
    if snapshot.books.is_empty() {
        return;
    }
    let keep: HashSet<String> = snapshot.books.iter().map(|b| format!("{}.jpg", cache_key(b))).collect();
    for dir in ["covers", "thumbs"] {
        let Ok(entries) = std::fs::read_dir(store.cache_dir().join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            if !keep.contains(&*entry.file_name().to_string_lossy()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_for_the_same_cover_at_once_do_not_share_a_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumbs/a.jpg");
        let handles: Vec<_> = (0..8u8)
            .map(|i| {
                let path = path.clone();
                std::thread::spawn(move || cached(&path, || Some(vec![i; 300_000])).unwrap())
            })
            .collect();
        for handle in handles {
            let data = handle.join().unwrap();
            assert!(data.iter().all(|b| *b == data[0]), "a cover is never a mix of two");
        }
        let saved = std::fs::read(&path).unwrap();
        assert!(saved.iter().all(|b| *b == saved[0]) && saved.len() == 300_000);
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no temporary files are left");
    }

    #[test]
    fn resizes_to_jpeg() {
        let image = image::RgbImage::from_pixel(1000, 1500, image::Rgb([200, 10, 10]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let thumb = resize(&png).unwrap();
        let decoded = image::load_from_memory(&thumb).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (THUMB_WIDTH, THUMB_HEIGHT));
        assert!(resize(b"junk").is_err());
    }

    #[test]
    fn cards_filter_fine_strokes_and_crop_to_physical_pixels() {
        // A one-pixel pattern should average to grey, not form stripes at 3:1.
        let image = image::RgbImage::from_fn(330, 459, |x, _| image::Rgb([if x % 2 == 0 { 255 } else { 0 }; 3]));
        let source = jpeg(image.into(), 95).unwrap();
        let card = card_jpeg(&source, Some((102, 153))).unwrap();
        let decoded = image::load_from_memory(&card).unwrap().to_luma8();
        assert_eq!(decoded.dimensions(), (102, 153));
        assert!(decoded.pixels().all(|p| (118..=138).contains(&p[0])));
        assert!(card_jpeg(&source, Some((0, 153))).is_none());
        assert!(card_jpeg(&source, Some((u32::MAX, 1))).is_none());
        assert!(card_jpeg(&source, Some((330, 459))).is_none());
    }

    #[test]
    fn catalog_master_preserves_small_images_and_supports_hidpi_and_legacy_cards() {
        for (w, h) in [(40, 60), (800, 1200)] {
            let image = image::RgbImage::from_pixel(w, h, image::Rgb([200, 10, 10]));
            let master = decode_catalog_thumb(&jpeg(image.into(), 95).unwrap()).unwrap();
            let decoded = image::load_from_memory(&master).unwrap();
            assert_eq!(
                (decoded.width(), decoded.height()),
                (w.min(CARD_WIDTH), h.min(CARD_HEIGHT))
            );
            for (size, expected) in [(None, (320, 480)), (Some((324, 488)), (324, 488))] {
                let card = card_jpeg(&master, size);
                if w == 40 {
                    assert!(card.is_none(), "don't invent detail by upscaling");
                } else {
                    let decoded = image::load_from_memory(&card.unwrap()).unwrap();
                    assert_eq!((decoded.width(), decoded.height()), expected);
                }
            }
        }
    }

    #[test]
    fn bounded_catalog_decoder_rejects_oversized_images() {
        let image = image::RgbImage::from_pixel(2200, 2200, image::Rgb([20, 40, 60]));
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 75))
            .unwrap();
        assert!(jpeg.len() < 6 * 1024 * 1024);
        assert!(decode_catalog_thumb(&jpeg).is_none());

        let image = image::RgbImage::from_pixel(4097, 1, image::Rgb([20, 40, 60]));
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_with_encoder(JpegEncoder::new_with_quality(&mut jpeg, 75))
            .unwrap();
        assert!(decode_catalog_thumb(&jpeg).is_none());
    }
}
