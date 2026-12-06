use crate::{
    catalog::{self, Catalog, PAGE_SIZE, Thumbnails},
    platform,
    render::{self, Composition, Format, Options, PreviewTile},
};
use image::{RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub sources: Vec<PathBuf>,
    pub excluded: HashSet<PathBuf>,
    pub recursive: bool,
    pub options: Options,
    pub format: Format,
    pub schedule: Schedule,
    pub close_to_tray: bool,
    pub last_update_check: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Schedule {
    pub enabled: bool,
    pub minutes: u32,
    pub apply: bool,
    pub directory: Option<PathBuf>,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            minutes: 30,
            apply: true,
            directory: None,
        }
    }
}

impl Schedule {
    pub fn ready(&self) -> bool {
        self.apply || self.directory.is_some()
    }

    pub fn runnable(&self) -> bool {
        self.enabled && self.ready()
    }
}

impl Default for Settings {
    fn default() -> Self {
        let mut options = Options::default();
        if let Some((width, height)) = platform::primary_resolution() {
            options.width = width;
            options.height = height;
        }
        Self {
            sources: Vec::new(),
            excluded: HashSet::new(),
            recursive: true,
            options: options.sanitize(),
            format: Format::Png,
            schedule: Schedule::default(),
            close_to_tray: false,
            last_update_check: None,
        }
    }
}

pub enum Task {
    Scan {
        settings: Settings,
        seed: u64,
        browse: Option<Browse>,
    },
    Browse(Browse),
    Generate {
        settings: Settings,
        seed: u64,
        browse: Option<Browse>,
    },
    Store(Settings),
    Redraw,
    Release,
    Scheduled {
        settings: Settings,
        seed: u64,
        preview: bool,
        browse: Option<Browse>,
    },
    Export(PathBuf, Format),
    Apply,
    UpdateChecked(u64),
}

#[derive(Clone, Default)]
pub struct Browse {
    pub page: usize,
    pub query: String,
    pub excluded_only: bool,
}

pub enum Event {
    Library {
        photos: Vec<Photo>,
        page: usize,
        pages: usize,
        total: usize,
        matched: usize,
        ready: usize,
        skipped: usize,
    },
    Preview {
        image: Option<RgbImage>,
        tiles: Vec<PreviewTile>,
        count: usize,
        portraits: usize,
        status: String,
    },
    Finished(String),
    Scheduled(String),
}

pub struct Photo {
    pub path: PathBuf,
    pub name: String,
    pub excluded: bool,
    pub pixels: Option<RgbaImage>,
}

pub fn start(data: PathBuf, settings: Settings) -> (Sender<Task>, Receiver<Event>) {
    let (tasks, queued) = channel();
    let (events, results) = channel();
    thread::spawn(move || {
        let mut worker = Worker {
            catalog: Catalog::open(&data),
            cache: Thumbnails::new(),
            unreadable: HashSet::new(),
            composition: None,
            settings,
            data,
        };
        while let Ok(task) = queued.recv() {
            if !worker.run(task, &events) {
                break;
            }
        }
    });
    (tasks, results)
}

struct Worker {
    catalog: Catalog,
    cache: Thumbnails,
    unreadable: HashSet<PathBuf>,
    composition: Option<Composition>,
    settings: Settings,
    data: PathBuf,
}

impl Worker {
    fn run(&mut self, task: Task, events: &Sender<Event>) -> bool {
        match task {
            Task::Scan {
                settings,
                seed,
                browse,
            } => {
                self.settings = settings;
                self.unreadable.clear();
                let cache_warning = self
                    .catalog
                    .scan(&self.settings.sources, self.settings.recursive)
                    .is_err();
                let save_warning = self.save_settings().is_err();
                let preview = self.preview(seed, save_warning || cache_warning);
                events.send(self.library(browse.as_ref())).is_ok() && events.send(preview).is_ok()
            }
            Task::Browse(browse) => {
                events.send(self.library(Some(&browse))).is_ok()
                    && events.send(Event::Finished("就绪".into())).is_ok()
            }
            Task::Generate {
                settings,
                seed,
                browse,
            } => {
                self.settings = settings;
                let save_warning = self.save_settings().is_err();
                let preview = self.preview(seed, save_warning);
                events.send(self.library(browse.as_ref())).is_ok() && events.send(preview).is_ok()
            }
            Task::Store(settings) => {
                self.settings = settings;
                let status = match self.save_settings() {
                    Ok(()) => "设置已保存",
                    Err(_) => "无法保存本地设置",
                };
                events.send(self.library(None)).is_ok()
                    && events.send(Event::Finished(status.into())).is_ok()
            }
            Task::Release => {
                self.cache.clear();
                true
            }
            Task::Redraw => {
                events.send(self.library(None)).is_ok()
                    && events
                        .send(self.render_preview("预览已恢复".into()))
                        .is_ok()
            }
            Task::Scheduled {
                settings,
                seed,
                preview,
                browse,
            } => {
                self.settings = settings;
                self.unreadable.clear();
                let _ = self
                    .catalog
                    .scan(&self.settings.sources, self.settings.recursive);
                let status = self.scheduled(seed);
                if preview {
                    events.send(self.library(browse.as_ref())).is_ok()
                        && events.send(self.render_preview(status)).is_ok()
                } else {
                    events.send(Event::Scheduled(status)).is_ok()
                }
            }
            Task::Export(path, format) => {
                let status = self
                    .export(&path, Some(format))
                    .map(|()| {
                        format!(
                            "已导出 {}",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        )
                    })
                    .unwrap_or_else(|error| format!("导出失败 · {error}"));
                events.send(Event::Finished(status)).is_ok()
            }
            Task::Apply => {
                let path = self.data.join("desktop.bmp");
                let status = self
                    .export(&path, None)
                    .and_then(|()| {
                        platform::apply_wallpaper(&path).map_err(|error| error.to_string())
                    })
                    .map(|()| "已设为 Windows 桌面壁纸".to_owned())
                    .unwrap_or_else(|error| format!("设置壁纸失败 · {error}"));
                events.send(Event::Finished(status)).is_ok()
            }
            Task::UpdateChecked(at) => {
                self.settings.last_update_check = Some(at);
                let _ = self.save_settings();
                true
            }
        }
    }

    fn save_settings(&self) -> std::io::Result<()> {
        catalog::write_json(&self.data.join("settings.json"), &self.settings)
    }

    fn library(&mut self, browse: Option<&Browse>) -> Event {
        let total = self.catalog.assets.len();
        let ready = self
            .catalog
            .assets
            .iter()
            .filter(|asset| {
                !self.settings.excluded.contains(&asset.path)
                    && !self.unreadable.contains(&asset.path)
            })
            .count();
        let matching: Vec<_> = browse
            .map(|browse| {
                let query = browse.query.trim().to_lowercase();
                self.catalog
                    .assets
                    .iter()
                    .filter(|asset| {
                        (!browse.excluded_only || self.settings.excluded.contains(&asset.path))
                            && (query.is_empty()
                                || asset
                                    .path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .to_lowercase()
                                    .contains(&query))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let matched = matching.len();
        let pages = matched.div_ceil(PAGE_SIZE);
        let page = browse.map_or(0, |browse| browse.page.min(pages.saturating_sub(1)));
        let photos = matching
            .into_iter()
            .skip(page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|asset| {
                let pixels = self
                    .cache
                    .get(asset, 225)
                    .ok()
                    .map(|pixels| (*pixels).clone());
                Photo {
                    name: asset
                        .path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    path: asset.path.clone(),
                    excluded: self.settings.excluded.contains(&asset.path),
                    pixels,
                }
            })
            .collect();
        Event::Library {
            photos,
            page,
            pages,
            total,
            matched,
            ready,
            skipped: self.catalog.skipped + self.unreadable.len(),
        }
    }

    fn preview(&mut self, seed: u64, save_warning: bool) -> Event {
        self.composition = None;
        let mut status = if self.settings.sources.is_empty() {
            "请添加图片来源"
        } else {
            "没有可用于拼贴的图片"
        }
        .to_owned();
        let mut image = None;
        let mut tiles = Vec::new();
        let (mut count, mut portraits) = (0, 0);
        for _ in 0..=12 {
            let assets: Vec<_> = self
                .catalog
                .assets
                .iter()
                .filter(|asset| {
                    !self.settings.excluded.contains(&asset.path)
                        && !self.unreadable.contains(&asset.path)
                })
                .collect();
            let Some(composition) = Composition::create(&assets, self.settings.options, seed)
            else {
                if !assets.is_empty() {
                    status = "无法匹配当前画布，请减少间距或图片数量".into();
                }
                break;
            };
            match composition.render(Some(&mut self.cache)) {
                Ok(rendered) => {
                    (count, portraits) = composition.counts();
                    image = Some(rendered);
                    tiles = composition.preview_tiles();
                    self.composition = Some(composition);
                    status = "预览已更新".into();
                    break;
                }
                Err(error) => {
                    self.unreadable.insert(error.path);
                    status = error.message;
                }
            }
        }
        let skipped = self.unreadable.len() + self.catalog.skipped;
        if skipped > 0 {
            status.push_str(&format!(" · 跳过 {skipped} 项"));
        }
        if save_warning {
            status.push_str(" · 本地缓存或设置写入失败");
        }
        Event::Preview {
            image,
            tiles,
            count,
            portraits,
            status,
        }
    }

    fn render_preview(&mut self, mut status: String) -> Event {
        let mut image = None;
        let mut tiles = Vec::new();
        let (mut count, mut portraits) = (0, 0);
        if let Some(composition) = &self.composition {
            match composition.render(Some(&mut self.cache)) {
                Ok(rendered) => {
                    image = Some(rendered);
                    (count, portraits) = composition.counts();
                    tiles = composition.preview_tiles();
                }
                Err(error) => status = format!("{status} · {}", error.message),
            }
        }
        Event::Preview {
            image,
            tiles,
            count,
            portraits,
            status,
        }
    }

    fn scheduled(&mut self, seed: u64) -> String {
        let schedule = self.settings.schedule.clone();
        if !schedule.enabled {
            return "定时生成未启用".into();
        }
        if !schedule.ready() {
            return "定时任务需要选择输出方式".into();
        }
        let mut error = "当前没有可用于定时拼贴的图片".to_owned();
        for _ in 0..=12 {
            let assets: Vec<_> = self
                .catalog
                .assets
                .iter()
                .filter(|asset| {
                    !self.settings.excluded.contains(&asset.path)
                        && !self.unreadable.contains(&asset.path)
                })
                .collect();
            let Some(composition) = Composition::create(&assets, self.settings.options, seed)
            else {
                break;
            };
            let full = match composition.render(None) {
                Ok(full) => full,
                Err(failed) => {
                    self.unreadable.insert(failed.path);
                    error = failed.message;
                    continue;
                }
            };
            self.composition = Some(composition);
            let mut outcomes = Vec::new();
            if schedule.apply {
                let path = self.data.join("desktop.bmp");
                let result = fs::create_dir_all(&self.data)
                    .map_err(|err| err.to_string())
                    .and_then(|_| {
                        render::save_desktop_bitmap(&full, &path).map_err(|err| err.to_string())
                    })
                    .and_then(|_| platform::apply_wallpaper(&path).map_err(|err| err.to_string()));
                outcomes.push(
                    result.map_or_else(|err| format!("更换失败：{err}"), |_| "已更换壁纸".into()),
                );
            }
            if let Some(directory) = schedule.directory {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let format = self.settings.format;
                let filename = format!(
                    "wallpaper-collage-auto-{now}-{seed:016x}.{}",
                    format.extension()
                );
                let result = render::save(&full, &directory.join(filename), format);
                outcomes.push(result.map_or_else(
                    |err| format!("自动保存失败：{err}"),
                    |_| "已自动保存".into(),
                ));
            }
            return outcomes.join(" · ");
        }
        format!("定时生成失败 · {error}")
    }

    fn export(&self, path: &Path, format: Option<Format>) -> Result<(), String> {
        let composition = self.composition.as_ref().ok_or("当前没有可导出的拼贴")?;
        if let Ok(existing) = path.canonicalize()
            && self
                .catalog
                .assets
                .iter()
                .any(|asset| asset.path == existing)
        {
            return Err("请选择其他文件名，以保留源图片".into());
        }
        let full = composition.render(None).map_err(|error| error.message)?;
        if let Some(format) = format {
            render::save(&full, path, format).map_err(|error| error.to_string())
        } else {
            fs::create_dir_all(&self.data).map_err(|error| error.to_string())?;
            render::save_desktop_bitmap(&full, path).map_err(|error| error.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    #[test]
    fn worker_scans_refreshes_and_exports_full_resolution_in_each_format() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("wallpaper-test-{}-{unique}", std::process::id()));
        let source = directory.join("source");
        let nested = source.join("nested");
        let output = directory.join("output");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&output).unwrap();
        let portrait = nested.join("portrait.PNG");
        RgbImage::from_pixel(80, 120, Rgb([240, 100, 40]))
            .save(&portrait)
            .unwrap();
        let panorama = source.join("landscape.bmp");
        RgbImage::from_pixel(160, 80, Rgb([20, 100, 130]))
            .save(&panorama)
            .unwrap();

        let mut settings = Settings {
            sources: vec![source.clone(), portrait.clone()],
            options: Options {
                width: 641,
                height: 361,
                minimum_count: 2,
                maximum_count: 2,
                ..Options::default()
            },
            ..Settings::default()
        };
        let (tasks, events) = start(directory.join("data"), settings.clone());
        let receive = || events.recv_timeout(Duration::from_secs(10)).unwrap();
        tasks
            .send(Task::Scan {
                settings: settings.clone(),
                seed: 42,
                browse: Some(Browse::default()),
            })
            .unwrap();
        match receive() {
            Event::Library {
                total: 2,
                ready: 2,
                photos,
                ..
            } => {
                assert!(photos.iter().all(|photo| photo.pixels.is_some()));
            }
            _ => panic!("expected one thumbnail per unique source image"),
        }
        assert!(matches!(
            receive(),
            Event::Preview {
                image: Some(_),
                count: 2,
                portraits: 1,
                ..
            }
        ));

        for format in [Format::Png, Format::Jpeg, Format::WebP] {
            let path = output.join(format!("test.{}", format.extension()));
            tasks.send(Task::Export(path.clone(), format)).unwrap();
            assert!(matches!(receive(), Event::Finished(status) if status.starts_with("已导出")));
            assert_eq!(image::image_dimensions(path).unwrap(), (641, 361));
        }

        let old = fs::read(&portrait).unwrap();
        tasks
            .send(Task::Export(portrait.clone(), Format::Png))
            .unwrap();
        assert!(matches!(receive(), Event::Finished(status) if status.starts_with("导出失败")));
        assert_eq!(fs::read(&portrait).unwrap(), old);

        let timed = source.join("timed");
        fs::create_dir(&timed).unwrap();
        settings.schedule = Schedule {
            enabled: true,
            apply: false,
            directory: Some(timed.clone()),
            ..Schedule::default()
        };
        tasks
            .send(Task::Scheduled {
                settings: settings.clone(),
                seed: 43,
                preview: false,
                browse: None,
            })
            .unwrap();
        assert!(matches!(receive(), Event::Scheduled(status) if status == "已自动保存"));
        let generated = fs::read_dir(timed).unwrap().next().unwrap().unwrap().path();
        assert!(catalog::is_scheduled_output(&generated));
        assert_eq!(image::image_dimensions(generated).unwrap(), (641, 361));

        settings.schedule.enabled = false;
        tasks
            .send(Task::Scheduled {
                settings: settings.clone(),
                seed: 44,
                preview: false,
                browse: None,
            })
            .unwrap();
        assert!(matches!(receive(), Event::Scheduled(status) if status == "定时生成未启用"));
        assert_eq!(
            fs::read_dir(settings.schedule.directory.as_ref().unwrap())
                .unwrap()
                .count(),
            1
        );

        fs::remove_file(panorama).unwrap();
        settings.excluded.insert(portrait.canonicalize().unwrap());
        let sources = std::mem::take(&mut settings.sources);
        tasks
            .send(Task::Scan {
                settings,
                seed: 42,
                browse: None,
            })
            .unwrap();
        assert!(matches!(receive(), Event::Library { total: 0, .. }));
        assert!(matches!(receive(), Event::Preview { image: None, .. }));

        let mut settings: Settings =
            catalog::read_json(&directory.join("data/settings.json")).unwrap();
        assert!(
            settings
                .excluded
                .contains(&portrait.canonicalize().unwrap())
        );
        settings.sources = sources;
        tasks
            .send(Task::Scan {
                settings,
                seed: 42,
                browse: Some(Browse {
                    page: 0,
                    query: "PORTRAIT".into(),
                    excluded_only: true,
                }),
            })
            .unwrap();
        assert!(matches!(
            receive(),
            Event::Library {
                total: 1,
                ready: 0,
                matched: 1,
                photos,
                ..
            } if photos[0].excluded
        ));
        assert!(matches!(receive(), Event::Preview { image: None, .. }));
        drop(tasks);
        fs::remove_dir_all(directory).unwrap();
    }
}
