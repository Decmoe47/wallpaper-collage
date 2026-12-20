use image::{ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage, metadata::Orientation};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs::{self, Metadata},
    io::{self, BufRead},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

const MAX_SOURCE_PIXELS: u64 = 40_000_000;
pub const PAGE_SIZE: usize = 24;
pub const METADATA_FILENAME: &str = "metadata-v1.json";

#[derive(Clone)]
pub struct Asset {
    pub path: PathBuf,
    pub dimensions: [u32; 2],
    fingerprint: Fingerprint,
}

impl Asset {
    pub fn aspect(&self) -> f64 {
        f64::from(self.dimensions[0]) / f64::from(self.dimensions[1])
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    bytes: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct CachedMetadata {
    fingerprint: Fingerprint,
    dimensions: Option<[u32; 2]>,
}

pub struct Catalog {
    pub assets: Vec<Asset>,
    pub skipped: usize,
    metadata: BTreeMap<PathBuf, CachedMetadata>,
    metadata_path: PathBuf,
    metadata_dirty: bool,
}

impl Catalog {
    pub fn open(directory: &Path) -> Self {
        let metadata_path = directory.join(METADATA_FILENAME);
        let metadata = read_json(&metadata_path).unwrap_or_default();
        Self {
            assets: Vec::new(),
            skipped: 0,
            metadata,
            metadata_path,
            metadata_dirty: false,
        }
    }

    pub fn scan(
        &mut self,
        sources: &[PathBuf],
        recursive: impl Fn(&Path) -> bool,
        is_generated: impl Fn(&Path) -> bool,
        stop: &AtomicBool,
        mut progress: impl FnMut(usize),
    ) -> io::Result<()> {
        let mut assets = Vec::new();
        let mut skipped = 0;
        let mut seen = HashSet::new();
        let mut pending: Vec<_> = sources
            .iter()
            .map(|path| (path.clone(), None, recursive(path)))
            .collect();
        let mut next_cache = BTreeMap::new();
        let data_directory = self
            .metadata_path
            .parent()
            .and_then(|path| path.canonicalize().ok());

        while let Some((path, info, recursive)) = pending.pop() {
            check_stop(stop)?;
            let (path, info) = if let Some(info) = info {
                (path, info)
            } else {
                match path
                    .canonicalize()
                    .and_then(|path| Ok((path.metadata()?, path)))
                {
                    Ok((info, path)) => (path, info),
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                }
            };
            if info.is_dir() {
                if data_directory.as_ref() == Some(&path) || !seen.insert((path.clone(), recursive))
                {
                    continue;
                }
                match fs::read_dir(&path) {
                    Ok(entries) => {
                        for entry in entries {
                            check_stop(stop)?;
                            match entry.and_then(|entry| scan_entry(entry, recursive)) {
                                Ok(Some((child, metadata))) => {
                                    pending.push((child, metadata, recursive))
                                }
                                Ok(None) => {}
                                Err(_) => skipped += 1,
                            }
                        }
                    }
                    Err(_) => skipped += 1,
                }
                continue;
            }
            if !info.is_file()
                || !supported(&path)
                || is_generated(&path)
                || next_cache.contains_key(&path)
            {
                continue;
            }

            let fingerprint = fingerprint(&info);
            let entry = match self
                .metadata
                .get(&path)
                .filter(|entry| entry.fingerprint == fingerprint)
            {
                Some(entry) => entry.clone(),
                None => CachedMetadata {
                    fingerprint,
                    dimensions: dimensions(&path).ok(),
                },
            };
            if let Some(dimensions) = entry.dimensions {
                assets.push(Asset {
                    path: path.clone(),
                    dimensions,
                    fingerprint,
                });
            } else {
                skipped += 1;
            }
            next_cache.insert(path, entry);
            progress(next_cache.len());
        }
        assets.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        check_stop(stop)?;
        self.assets = assets;
        self.skipped = skipped;
        if next_cache != self.metadata {
            self.metadata = next_cache;
            self.metadata_dirty = true;
        }
        if self.metadata_dirty {
            write_json(&self.metadata_path, &self.metadata)?;
            self.metadata_dirty = false;
        }
        Ok(())
    }
}

fn check_stop(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn scan_entry(
    entry: fs::DirEntry,
    recursive: bool,
) -> io::Result<Option<(PathBuf, Option<Metadata>)>> {
    let kind = entry.file_type()?;
    let path = entry.path();
    if kind.is_dir() {
        return Ok(recursive.then_some((path, None)));
    }
    if !supported(&path) || is_scheduled_output(&path) {
        return Ok(None);
    }
    // Windows supplies regular-file metadata with the directory listing.
    let info = if kind.is_file() {
        Some(entry.metadata()?)
    } else {
        None
    };
    Ok(Some((path, info)))
}

fn supported(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["jpg", "jpeg", "png", "webp", "bmp"]
                .iter()
                .any(|candidate| ext.eq_ignore_ascii_case(candidate))
        })
}

pub fn is_scheduled_output(path: &Path) -> bool {
    path.file_stem()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("wallpaper-collage-auto-"))
        .and_then(|name| name.split_once('-'))
        .is_some_and(|(time, seed)| {
            !time.is_empty()
                && time.bytes().all(|ch| ch.is_ascii_digit())
                && seed.len() == 16
                && seed.bytes().all(|ch| ch.is_ascii_hexdigit())
        })
}

fn fingerprint(info: &Metadata) -> Fingerprint {
    Fingerprint {
        bytes: info.len(),
        modified: info.modified().ok(),
    }
}

fn reader(path: &Path) -> image::ImageResult<ImageReader<io::BufReader<fs::File>>> {
    let mut reader = io::BufReader::new(fs::File::open(path)?);
    let format =
        image::guess_format(reader.fill_buf()?).or_else(|_| ImageFormat::from_path(path))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(24_000);
    limits.max_image_height = Some(24_000);
    limits.max_alloc = Some(320_000_000);
    let mut reader = ImageReader::with_format(reader, format);
    reader.limits(limits);
    Ok(reader)
}

fn check_source_size(width: u32, height: u32) -> image::ImageResult<()> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_SOURCE_PIXELS {
        return Err(image::ImageError::Limits(
            image::error::LimitError::from_kind(image::error::LimitErrorKind::DimensionError),
        ));
    }
    Ok(())
}

fn dimensions(path: &Path) -> image::ImageResult<[u32; 2]> {
    use Orientation::*;
    let reader = reader(path)?;
    let ((width, height), orientation) = if reader.format() == Some(ImageFormat::Jpeg) {
        // The image crate's JPEG decoder buffers the entire file even for header queries.
        let options = zune_jpeg::zune_core::options::DecoderOptions::default()
            .set_strict_mode(false)
            .set_max_width(24_000)
            .set_max_height(24_000);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(reader.into_inner(), options);
        decoder.decode_headers().map_err(io::Error::other)?;
        let (width, height) = decoder.dimensions().unwrap();
        let orientation = decoder
            .exif()
            .and_then(|exif| Orientation::from_exif_chunk(exif))
            .unwrap_or(NoTransforms);
        ((width as u32, height as u32), orientation)
    } else {
        let mut decoder = reader.into_decoder()?;
        (decoder.dimensions(), decoder.orientation()?)
    };
    check_source_size(width, height)?;
    Ok(match orientation {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => [height, width],
        _ => [width, height],
    })
}

pub fn decode(asset: &Asset) -> image::ImageResult<image::DynamicImage> {
    if fingerprint(&asset.path.metadata()?) != asset.fingerprint {
        return Err(io::Error::other("图片文件已更改，请刷新来源后重试").into());
    }
    decode_path(&asset.path)
}

pub fn decode_path(path: &Path) -> image::ImageResult<image::DynamicImage> {
    let mut decoder = reader(path)?.into_decoder()?;
    let (width, height) = decoder.dimensions();
    check_source_size(width, height)?;
    let orientation = decoder.orientation()?;
    let mut source = image::DynamicImage::from_decoder(decoder)?;
    source.apply_orientation(orientation);
    Ok(source)
}

pub struct Thumbnails {
    images: VecDeque<Thumbnail>,
    bytes: usize,
}

struct Thumbnail {
    path: PathBuf,
    fingerprint: Fingerprint,
    edge: u32,
    pixels: Rc<RgbaImage>,
}

impl Thumbnails {
    pub fn clear(&mut self) {
        self.images.clear();
        self.images.shrink_to_fit();
        self.bytes = 0;
    }
    pub fn new() -> Self {
        Self {
            images: VecDeque::new(),
            bytes: 0,
        }
    }

    pub fn get(&mut self, asset: &Asset, edge: u32) -> image::ImageResult<Rc<RgbaImage>> {
        let original_edge = asset.dimensions[0].max(asset.dimensions[1]);
        let cached = self
            .images
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.path == asset.path
                    && entry.fingerprint == asset.fingerprint
                    && entry.edge >= edge.min(original_edge)
            })
            .min_by_key(|(_, entry)| entry.edge.abs_diff(edge))
            .map(|(index, _)| index);
        let pixels = if let Some(index) = cached {
            let entry = self.images.remove(index).unwrap();
            let pixels = Rc::clone(&entry.pixels);
            let size = entry.edge;
            self.images.push_back(entry);
            if size == edge || original_edge <= edge {
                return Ok(pixels);
            }
            let (w, h) = pixels.dimensions();
            let scale = f64::from(edge) / f64::from(w.max(h));
            let bound = |size: u32| (f64::from(size) * scale).round().max(1.0) as u32;
            image::imageops::thumbnail(&*pixels, bound(w), bound(h))
        } else {
            let source = decode(asset)?;
            if original_edge > edge {
                source.thumbnail(edge, edge).into_rgba8()
            } else {
                source.into_rgba8()
            }
        };
        let pixels = Rc::new(pixels);
        self.bytes += pixels.len();
        self.images.push_back(Thumbnail {
            path: asset.path.clone(),
            fingerprint: asset.fingerprint,
            edge,
            pixels: Rc::clone(&pixels),
        });
        while self.bytes > 32 * 1024 * 1024 || self.images.len() > 160 {
            self.bytes -= self.images.pop_front().unwrap().pixels.len();
        }
        Ok(pixels)
    }
}

pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_reader(io::BufReader::new(
        fs::File::open(path)?,
    ))?)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    use io::Write;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = io::BufWriter::new(fs::File::create(&temp)?);
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    drop(file);
    fs::rename(temp, path)
}
