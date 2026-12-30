use crate::{
    catalog::{Asset, Thumbnails, decode},
    layout::{self, Fill, Rect, Tile},
};
use image::{
    ExtendedColorType, ImageEncoder, Rgb, RgbImage, RgbaImage,
    codecs::{bmp::BmpEncoder, jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    imageops::{self, FilterType},
};
use serde::{Deserialize, Serialize};
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(from = "SavedOptions")]
pub struct Options {
    pub width: u32,
    pub height: u32,
    pub minimum_count: usize,
    pub maximum_count: usize,
    pub single_probability: u32,
    pub gap: u32,
    pub emphasis: u32,
    pub crop: bool,
    pub background: usize,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedOptions {
    width: Option<u32>,
    height: Option<u32>,
    minimum_count: Option<usize>,
    maximum_count: Option<usize>,
    count: Option<usize>,
    variation: Option<usize>,
    single_probability: Option<u32>,
    gap: Option<u32>,
    emphasis: Option<u32>,
    crop: Option<bool>,
    background: Option<usize>,
}

impl From<SavedOptions> for Options {
    fn from(saved: SavedOptions) -> Self {
        let defaults = Self::default();
        let spread = saved.variation.unwrap_or(2).min(8);
        let (minimum, maximum) = saved
            .count
            .map_or((defaults.minimum_count, defaults.maximum_count), |count| {
                (count.saturating_sub(spread), count.saturating_add(spread))
            });
        Self {
            width: saved.width.unwrap_or(defaults.width),
            height: saved.height.unwrap_or(defaults.height),
            minimum_count: saved.minimum_count.unwrap_or(minimum),
            maximum_count: saved.maximum_count.unwrap_or(maximum),
            single_probability: saved
                .single_probability
                .unwrap_or(defaults.single_probability),
            gap: saved.gap.unwrap_or(defaults.gap),
            emphasis: saved.emphasis.unwrap_or(defaults.emphasis),
            crop: saved.crop.unwrap_or(defaults.crop),
            background: saved.background.unwrap_or(defaults.background),
        }
        .sanitize()
    }
}

pub const BACKGROUNDS: [[u8; 3]; 3] = [[21, 27, 25], [235, 231, 220], [44, 53, 67]];

impl Default for Options {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            minimum_count: 4,
            maximum_count: 8,
            single_probability: 0,
            gap: 12,
            emphasis: 55,
            crop: true,
            background: 0,
        }
    }
}

impl Options {
    pub fn sanitize(mut self) -> Self {
        if !valid_size(self.width, self.height) {
            (self.width, self.height) = (1920, 1080);
        }
        self.maximum_count = self.maximum_count.clamp(1, layout::MAX_IMAGES);
        self.minimum_count = self.minimum_count.clamp(1, self.maximum_count);
        self.single_probability = self.single_probability.min(100);
        self.gap = self.gap.min(32);
        self.emphasis = self.emphasis.min(100);
        self.background = self.background.min(BACKGROUNDS.len() - 1);
        self
    }
}

pub fn valid_size(width: u32, height: u32) -> bool {
    (320..=8192).contains(&width)
        && (240..=8192).contains(&height)
        && u64::from(width) * u64::from(height) <= 40_000_000
}

#[derive(Clone)]
pub struct Composition {
    options: Options,
    tiles: Vec<Placement>,
}

#[derive(Clone)]
struct Placement {
    missing: bool,
    asset: Asset,
    destination: Rect,
    source: SourceRegion,
}

pub struct PreviewTile {
    pub missing: bool,
    pub path: PathBuf,
    pub bounds: [f32; 4],
}

pub struct RenderError {
    pub path: PathBuf,
    pub message: String,
}

impl Composition {
    pub fn create(assets: &[&Asset], options: Options, seed: u64) -> Result<Self, &'static str> {
        Self::build(assets, options, seed, false)
    }

    pub fn replay(assets: &[&Asset], options: Options, seed: u64) -> Result<Self, &'static str> {
        Self::build(assets, options, seed, true)
    }

    fn build(
        assets: &[&Asset],
        options: Options,
        seed: u64,
        replay: bool,
    ) -> Result<Self, &'static str> {
        let aspects: Vec<_> = assets.iter().map(|asset| asset.aspect()).collect();
        let fill = if options.crop {
            Fill::Gentle
        } else {
            Fill::Contain
        };
        let canvas = Rect {
            x: 0,
            y: 0,
            w: options.width,
            h: options.height,
        };
        let count = layout::choose_count(
            options.minimum_count,
            options.maximum_count,
            assets.len(),
            seed,
        );
        let single = if replay {
            (assets.len() == 1).then_some(0)
        } else {
            layout::choose_single(
                &aspects,
                canvas.aspect(),
                if count == 1 && options.minimum_count == 1 {
                    100
                } else {
                    options.single_probability
                },
                seed,
                |i| {
                    let [w, h] = assets[i].dimensions;
                    w >= (options.width * 4).div_ceil(5) && h >= (options.height * 4).div_ceil(5)
                },
            )
        };
        let tiles = if let Some(image) = single {
            vec![Tile {
                image,
                rect: canvas,
            }]
        } else {
            if !replay && (options.single_probability == 100 || options.maximum_count == 1) {
                return Err(tr!(
                    "没有匹配目标尺寸的单图，请添加匹配图片或调整张数和单图概率",
                    "No matching single image. Add matching images or adjust the count and probability.",
                    "サイズに合う画像がありません。画像を追加するか枚数と単独表示の確率を調整してください"
                ));
            }
            if assets.len() < 2 {
                return Err(tr!(
                    "拼贴至少需要 2 张可用图片",
                    "A collage needs at least 2 available images",
                    "コラージュには使用可能な画像が 2 枚以上必要です"
                ));
            }
            layout::generate(
                &aspects,
                (options.width, options.height),
                options.gap,
                count.max(2),
                options.emphasis,
                fill,
                seed,
            )
        };
        if tiles.is_empty() {
            return Err(tr!(
                "无法匹配当前画布，请减少间距或图片数量",
                "Images do not fit. Reduce spacing or image count.",
                "キャンバスに収まりません。間隔または枚数を減らしてください"
            ));
        }
        Ok(Self {
            options,
            tiles: tiles
                .into_iter()
                .map(|Tile { image, rect }| {
                    let asset = assets[image].clone();
                    let (destination, source) = framing(rect, asset.aspect(), fill);
                    Placement {
                        missing: false,
                        asset,
                        destination,
                        source,
                    }
                })
                .collect(),
        })
    }

    pub fn mark_missing(&mut self, path: &Path) {
        for tile in &mut self.tiles {
            if tile.asset.path == path {
                tile.missing = true;
            }
        }
    }

    pub fn preview_tiles(&self) -> Vec<PreviewTile> {
        let w = self.options.width as f32;
        let h = self.options.height as f32;
        self.tiles
            .iter()
            .map(|tile| PreviewTile {
                missing: tile.missing,
                path: tile.asset.path.clone(),
                bounds: [
                    tile.destination.x as f32 / w,
                    tile.destination.y as f32 / h,
                    tile.destination.w as f32 / w,
                    tile.destination.h as f32 / h,
                ],
            })
            .collect()
    }

    pub fn source_paths(&self) -> impl Iterator<Item = &Path> {
        self.tiles
            .iter()
            .filter(|tile| !tile.missing)
            .map(|tile| tile.asset.path.as_path())
    }

    pub fn counts(&self) -> (usize, usize) {
        (
            self.tiles.len(),
            self.tiles
                .iter()
                .filter(|tile| tile.asset.aspect() <= 0.91)
                .count(),
        )
    }

    pub fn render(
        &self,
        mut cache: Option<&mut Thumbnails>,
        stop: Option<&AtomicBool>,
    ) -> Result<RgbImage, RenderError> {
        let options = self.options;
        let preview = cache.is_some();
        let ratio = if preview {
            (1280.0 / f64::from(options.width))
                .min(900.0 / f64::from(options.height))
                .min(1.0)
        } else {
            1.0
        };
        let scale = |edge: u32| (f64::from(edge) * ratio).round() as u32;
        let background = Rgb(BACKGROUNDS[options.background]);
        let mut canvas =
            RgbImage::from_pixel(scale(options.width), scale(options.height), background);

        for Placement {
            missing,
            asset,
            destination: rect,
            source: crop,
        } in &self.tiles
        {
            if *missing {
                continue;
            }
            if stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return Err(RenderError {
                    path: asset.path.clone(),
                    message: tr!(
                        "已停止读取图片",
                        "Loading stopped",
                        "読み込みを停止しました"
                    )
                    .into(),
                });
            }
            let x = scale(rect.x);
            let y = scale(rect.y);
            let w = scale(rect.x + rect.w) - x;
            let h = scale(rect.y + rect.h) - y;
            if w == 0 || h == 0 {
                continue;
            }
            let resized = if let Some(cache) = cache.as_deref_mut() {
                cache
                    .get(asset, 1400)
                    .map(|pixels| resize(&pixels, *crop, w, h, FilterType::Triangle))
            } else {
                decode(asset)
                    .map(|pixels| resize(&pixels.into_rgba8(), *crop, w, h, FilterType::CatmullRom))
            }
            .map_err(|error| RenderError {
                path: asset.path.clone(),
                message: tr_format!(
                    "无法读取 {}：{error}",
                    "Cannot read {}: {error}",
                    "{} を読み込めません：{error}",
                    asset.path.file_name().unwrap_or_default().to_string_lossy()
                ),
            })?;

            for (column, row, pixel) in resized.enumerate_pixels() {
                let [r, g, b, alpha] = pixel.0;
                let alpha = u16::from(alpha);
                let blend = |foreground: u8, background: u8| {
                    ((u16::from(foreground) * alpha + u16::from(background) * (255 - alpha) + 127)
                        / 255) as u8
                };
                canvas.put_pixel(
                    x + column,
                    y + row,
                    Rgb([
                        blend(r, background[0]),
                        blend(g, background[1]),
                        blend(b, background[2]),
                    ]),
                );
            }
        }
        Ok(canvas)
    }
}

#[derive(Clone, Copy)]
struct SourceRegion {
    width: f64,
    height: f64,
}

fn framing(tile: Rect, aspect: f64, fill: Fill) -> (Rect, SourceRegion) {
    let frame = tile.aspect();
    if fill.can_crop(aspect, frame) {
        return (
            tile,
            SourceRegion {
                width: (frame / aspect).min(1.0),
                height: (aspect / frame).min(1.0),
            },
        );
    }
    (
        layout::contain(tile, aspect),
        SourceRegion {
            width: 1.0,
            height: 1.0,
        },
    )
}

fn resize(
    source: &RgbaImage,
    crop: SourceRegion,
    width: u32,
    height: u32,
    filter: FilterType,
) -> RgbaImage {
    let w = ((f64::from(source.width()) * crop.width).round() as u32).clamp(1, source.width());
    let h = ((f64::from(source.height()) * crop.height).round() as u32).clamp(1, source.height());
    let area = imageops::crop_imm(
        source,
        (source.width() - w) / 2,
        (source.height() - h) / 2,
        w,
        h,
    );
    imageops::resize(&*area, width, height, filter)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Png,
    Jpeg,
    WebP,
}

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
        }
    }
}

pub fn save(canvas: &RgbImage, path: &Path, format: Format) -> Result<(), Box<dyn Error>> {
    write_image(path, |writer| encode(canvas, writer, format))
}

pub fn encode(canvas: &RgbImage, writer: impl Write, format: Format) -> image::ImageResult<()> {
    let (w, h) = canvas.dimensions();
    let data = canvas.as_raw();
    let color = ExtendedColorType::Rgb8;
    match format {
        Format::Png => PngEncoder::new(writer).write_image(data, w, h, color),
        Format::Jpeg => JpegEncoder::new_with_quality(writer, 93).write_image(data, w, h, color),
        Format::WebP => WebPEncoder::new_lossless(writer).write_image(data, w, h, color),
    }
}

pub fn save_desktop_bitmap(canvas: &RgbImage, path: &Path) -> Result<(), Box<dyn Error>> {
    write_image(path, |writer| {
        BmpEncoder::new(writer).encode(
            canvas.as_raw(),
            canvas.width(),
            canvas.height(),
            ExtendedColorType::Rgb8,
        )
    })
}

fn write_image(
    path: &Path,
    encode: impl FnOnce(&mut BufWriter<fs::File>) -> image::ImageResult<()>,
) -> Result<(), Box<dyn Error>> {
    static NEXT_FILE: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_file_name(format!(
        ".wallpaper-{}-{}.tmp",
        std::process::id(),
        NEXT_FILE.fetch_add(1, Ordering::Relaxed),
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| -> Result<(), Box<dyn Error>> {
        let mut writer = BufWriter::new(file);
        encode(&mut writer)?;
        writer.flush()?;
        drop(writer);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_count_and_variation_migrate_to_an_inclusive_range() {
        let options: Options =
            serde_json::from_str(r#"{"count":2,"variation":2,"gap":8,"crop":false}"#).unwrap();
        assert_eq!((options.minimum_count, options.maximum_count), (1, 4));
        assert_eq!(options.gap, 8);
        assert!(!options.crop);
        let encoded = serde_json::to_value(options).unwrap();
        assert_eq!(encoded["minimum_count"], 1);
        assert_eq!(encoded["maximum_count"], 4);
        assert!(encoded.get("variation").is_none());
    }

    #[test]
    fn framing_preserves_portraits_when_crop_would_be_large() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: 200,
            h: 300,
        };
        let (full, region) = framing(tile, 0.4, Fill::Gentle);
        assert_eq!(
            full,
            Rect {
                x: 40,
                y: 0,
                w: 120,
                h: 300
            }
        );
        assert_eq!(region.height, 1.0);
        let (covered, region) = framing(tile, 0.6, Fill::Gentle);
        assert_eq!(covered, tile);
        assert!((region.height - 0.9).abs() < 0.0001);
        let (full, region) = framing(tile, 0.6, Fill::Contain);
        assert_eq!(full.w, 180);
        assert_eq!(region.height, 1.0);
    }
}
