use image::{ImageDecoder, ImageReader, Limits, RgbaImage};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
    rc::Rc,
    time::SystemTime,
};

const MAX_SOURCE_PIXELS: u64 = 40_000_000;
pub const PAGE_SIZE: usize = 24;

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
}

impl Catalog {
    pub fn open(directory: &Path) -> Self {
        let metadata_path = directory.join("metadata-v1.json");
        let metadata = read_json(&metadata_path).unwrap_or_default();
        Self {
            assets: Vec::new(),
            skipped: 0,
            metadata,
            metadata_path,
        }
    }

    pub fn scan(&mut self, sources: &[PathBuf], recursive: bool) -> io::Result<()> {
        self.assets.clear();
        self.skipped = 0;
        let mut seen = HashSet::new();
        let mut pending = sources.to_vec();
        let mut next_cache = BTreeMap::new();

        while let Some(path) = pending.pop() {
            let (path, info) = match path
                .canonicalize()
                .and_then(|path| Ok((path.clone(), path.metadata()?)))
            {
                Ok(result) => result,
                Err(_) => {
                    self.skipped += 1;
                    continue;
                }
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            if info.is_dir() {
                match fs::read_dir(&path) {
                    Ok(entries) => {
                        for entry in entries {
                            match entry.and_then(|entry| Ok((entry.file_type()?, entry.path()))) {
                                Ok((kind, child)) if kind.is_dir() && recursive => {
                                    pending.push(child)
                                }
                                Ok((kind, child))
                                    if !kind.is_dir()
                                        && supported(&child)
                                        && !is_scheduled_output(&child) =>
                                {
                                    pending.push(child)
                                }
                                Ok(_) => {}
                                Err(_) => self.skipped += 1,
                            }
                        }
                    }
                    Err(_) => self.skipped += 1,
                }
                continue;
            }
            if !info.is_file() || !supported(&path) {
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
                self.assets.push(Asset {
                    path: path.clone(),
                    dimensions,
                    fingerprint,
                });
            } else {
                self.skipped += 1;
            }
            next_cache.insert(path, entry);
        }
        self.assets.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        if next_cache == self.metadata {
            return Ok(());
        }
        self.metadata = next_cache;
        write_json(&self.metadata_path, &self.metadata)
    }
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
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(24_000);
    limits.max_image_height = Some(24_000);
    limits.max_alloc = Some(320_000_000);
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
    use image::metadata::Orientation::*;
    let mut decoder = reader(path)?.into_decoder()?;
    let (width, height) = decoder.dimensions();
    check_source_size(width, height)?;
    Ok(match decoder.orientation()? {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => [height, width],
        _ => [width, height],
    })
}

pub fn decode(asset: &Asset) -> image::ImageResult<image::DynamicImage> {
    if fingerprint(&asset.path.metadata()?) != asset.fingerprint {
        return Err(io::Error::other("图片文件已更改，请刷新来源后重试").into());
    }
    let mut decoder = reader(&asset.path)?.into_decoder()?;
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
