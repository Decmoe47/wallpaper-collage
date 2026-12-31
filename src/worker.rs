use crate::{
    catalog::{self, Asset, Catalog, GenerationSource, PAGE_SIZE, Thumbnails},
    current_output::{self, CurrentOutput},
    platform,
    render::{self, Composition, Format, Options, PreviewTile},
};
use image::{RgbImage, RgbaImage};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, SyncSender, channel, sync_channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: crate::i18n::Language,
    pub sources: Vec<PathBuf>,
    pub disabled_folders: HashSet<PathBuf>,
    pub excluded: HashSet<PathBuf>,
    pub recursive: bool,
    pub recursion_exceptions: HashSet<PathBuf>,
    pub options: Options,
    pub format: Format,
    pub schedule: Schedule,
    pub random_schedule: RandomSchedule,
    #[serde(alias = "current_links")]
    pub current_output: CurrentOutput,
    pub sync_lock_screen: bool,
    pub close_to_tray: bool,
    pub compress_copy: bool,
    pub copy_limit_mb: u32,
    pub hotkey: String,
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RandomSchedule {
    pub lock_screen: bool,
    pub enabled: bool,
    pub minutes: u32,
    pub output: CurrentOutput,
}

impl Default for RandomSchedule {
    fn default() -> Self {
        Self {
            enabled: false,
            minutes: 30,
            lock_screen: false,
            output: CurrentOutput::default(),
        }
    }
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

impl Settings {
    // Return whether enabling this source displaced the other one.
    pub fn set_lock_screen(&mut self, random: bool, enabled: bool) -> bool {
        let (selected, other) = if random {
            (
                &mut self.random_schedule.lock_screen,
                &mut self.sync_lock_screen,
            )
        } else {
            (
                &mut self.sync_lock_screen,
                &mut self.random_schedule.lock_screen,
            )
        };
        *selected = enabled;
        enabled && std::mem::take(other)
    }

    pub fn random_conflict(&self) -> bool {
        let Some(random) = &self.random_schedule.output.directory else {
            return false;
        };
        self.conflicts_with(random, true)
    }

    pub fn conflicts_with(&self, random: &Path, independent: bool) -> bool {
        let others = if independent {
            [&self.current_output.directory, &self.schedule.directory]
        } else {
            [&self.random_schedule.output.directory, &None]
        };
        others.into_iter().flatten().any(|other| {
            random == other
                || match (random.canonicalize(), other.canonicalize()) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => random.as_os_str().eq_ignore_ascii_case(other.as_os_str()),
                }
        })
    }

    pub fn schedule_state(&self, independent: bool) -> (bool, bool, u32) {
        if independent {
            let task = &self.random_schedule;
            (
                task.enabled,
                (task.lock_screen || task.output.directory.is_some()) && !self.random_conflict(),
                task.minutes,
            )
        } else {
            let task = &self.schedule;
            (
                task.enabled,
                task.apply || task.directory.is_some(),
                task.minutes,
            )
        }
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
            disabled_folders: HashSet::new(),
            excluded: HashSet::new(),
            recursive: true,
            recursion_exceptions: HashSet::new(),
            options: options.sanitize(),
            format: Format::Png,
            schedule: Schedule::default(),
            random_schedule: RandomSchedule::default(),
            current_output: CurrentOutput::default(),
            sync_lock_screen: false,
            language: Default::default(),
            close_to_tray: false,
            compress_copy: false,
            copy_limit_mb: 10,
            hotkey: "Ctrl+Shift+W".into(),
            last_update_check: None,
        }
    }
}

pub enum Task {
    Recycle(PathBuf),
    Scan {
        settings: Settings,
        seed: u64,
        browse: Option<Browse>,
    },
    Browse(Browse),
    History {
        page: usize,
        query: String,
    },
    Generate {
        settings: Settings,
        seed: u64,
        browse: Option<Browse>,
        source: GenerationSource,
    },
    ReplayHistory {
        paths: Vec<PathBuf>,
        seed: u64,
    },
    Store(Settings),
    SavePreferences(Settings),
    Redraw,
    Release,
    Scheduled {
        independent: bool,
        settings: Settings,
        seed: u64,
        preview: bool,
        browse: Option<Browse>,
    },
    Export(PathBuf, Format),
    Apply,
    UpdateChecked(u64),
}

impl Task {
    pub fn can_stop_reading(&self) -> bool {
        matches!(
            self,
            Self::Scan { .. } | Self::Browse(_) | Self::Redraw | Self::Scheduled { .. }
        )
    }
}

#[derive(Clone, Default)]
pub struct Browse {
    pub page: usize,
    pub page_size: Option<usize>,
    pub query: String,
    pub exclusion: ExclusionFilter,
}

#[derive(Clone, Copy, Default)]
pub enum ExclusionFilter {
    #[default]
    All,
    Excluded,
    Included,
}

impl ExclusionFilter {
    fn matches(self, excluded: bool) -> bool {
        match self {
            Self::All => true,
            Self::Excluded => excluded,
            Self::Included => !excluded,
        }
    }
}

pub enum Event {
    Recycled(PathBuf),
    Progress(String),
    ScanCancelled {
        sources: Vec<PathBuf>,
        disabled_folders: HashSet<PathBuf>,
        recursive: bool,
        recursion_exceptions: HashSet<PathBuf>,
    },
    Library {
        photos: Vec<Photo>,
        page: usize,
        page_size: usize,
        pages: usize,
        total: usize,
        matched: usize,
        ready: usize,
        skipped: usize,
    },
    History {
        batches: Vec<HistoryPageBatch>,
        page: usize,
        pages: usize,
        filtered: bool,
    },
    Preview {
        image: Option<RgbImage>,
        tiles: Vec<PreviewTile>,
        count: usize,
        portraits: usize,
        status: String,
    },
    Finished(String),
    PreferencesSaved(Result<(), String>),
    Scheduled(String),
    OutputPending(u64),
    OutputFinished {
        id: u64,
        error: Option<String>,
    },
}

pub struct Photo {
    pub path: PathBuf,
    pub name: String,
    pub excluded: bool,
    pub excluded_by_folder: bool,
    pub pixels: Option<RgbaImage>,
}

pub struct HistoryPageBatch {
    pub generated_at: u64,
    pub source: GenerationSource,
    pub paths: Vec<PathBuf>,
    pub photos: Vec<Photo>,
}

pub fn start(
    data: PathBuf,
    settings: Settings,
) -> (Sender<Task>, Receiver<Event>, Arc<AtomicBool>) {
    let (tasks, queued) = channel();
    let (events, results) = channel();
    let stop = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop);
    thread::spawn(move || {
        let mut worker = Worker::new(data, settings, worker_stop, events.clone());
        while let Ok(task) = queued.recv() {
            if !worker.run(task, &events) {
                break;
            }
        }
    });
    (tasks, results, stop)
}

pub fn read_cancelled() -> &'static str {
    tr!(
        "已停止读取图片",
        "Loading stopped",
        "読み込みを停止しました"
    )
}

struct OutputJob {
    lock_screen: bool,
    id: u64,
    options: CurrentOutput,
    format: Format,
    composition: Option<Arc<Composition>>,
    rendered: Option<RgbImage>,
    cancelled: Arc<AtomicBool>,
}

struct OutputQueue {
    wake: SyncSender<()>,
    pending: Arc<Mutex<Option<OutputJob>>>,
    destination: Arc<Mutex<Option<PathBuf>>>,
    last_job: Option<Arc<AtomicBool>>,
    next_id: u64,
    enabled: bool,
}

impl OutputQueue {
    fn start(data: PathBuf, events: Sender<Event>) -> Self {
        let (wake, requests) = sync_channel(1);
        let pending = Arc::new(Mutex::new(None::<OutputJob>));
        let destination = Arc::new(Mutex::new(None));
        let jobs = Arc::clone(&pending);
        let target = Arc::clone(&destination);
        thread::spawn(move || {
            while requests.recv().is_ok() {
                let job = jobs.lock().unwrap().take();
                if let Some(mut job) = job {
                    let result = job.run(&data, &target);
                    if !job.cancelled.load(Ordering::Relaxed) {
                        let _ = events.send(Event::OutputFinished {
                            id: job.id,
                            error: result.err().map(|error| {
                                tr_format!(
                                    "更新当前壁纸文件失败：{error}",
                                    "Cannot update current wallpaper files: {error}",
                                    "現在の壁紙ファイルを更新できません：{error}"
                                )
                            }),
                        });
                    }
                }
            }
        });
        Self {
            wake,
            pending,
            destination,
            last_job: None,
            next_id: 0,
            enabled: false,
        }
    }

    fn submit(&self, job: Option<OutputJob>) {
        if let Some(job) = job {
            *self.pending.lock().unwrap() = Some(job);
            // A queued wake already covers the newest request in the slot.
            let _ = self.wake.try_send(());
        }
    }
}

impl OutputJob {
    fn run(
        &mut self,
        data: &Path,
        target: &Mutex<Option<PathBuf>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.options.directory.is_none() || self.composition.is_none() {
            current_output::clear(data)?;
            *target.lock().unwrap() = None;
            if !self.lock_screen {
                return Ok(());
            }
        }
        let Some(composition) = &self.composition else {
            return Ok(());
        };
        let rendered = match self.rendered.take() {
            Some(rendered) => rendered,
            None => composition
                .render(None, Some(&self.cancelled))
                .map_err(|error| io::Error::other(error.message))?,
        };
        if self.cancelled.load(Ordering::Relaxed) {
            return Ok(());
        }
        let lock_result = if self.lock_screen {
            sync_lock_screen(&rendered)
        } else {
            Ok(())
        };
        let Some(directory) = &self.options.directory else {
            return lock_result;
        };
        let directory = directory.canonicalize()?;
        // Retain the previous files while the new full-size wallpaper is rendering.
        {
            let mut target = target.lock().unwrap();
            if self.cancelled.load(Ordering::Relaxed) {
                return Ok(());
            }
            *target = Some(directory.clone());
        }
        current_output::clear(data)?;
        let sources = self
            .options
            .include_sources
            .then(|| composition.source_paths())
            .into_iter()
            .flatten();
        current_output::publish(
            data,
            &directory,
            &rendered,
            self.format,
            self.options.mode,
            false,
            sources,
        )?;
        lock_result
    }
}

fn sync_lock_screen(image: &RgbImage) -> Result<(), Box<dyn std::error::Error>> {
    platform::apply_lock_screen(image).map_err(|err| {
        tr_format!(
            "锁屏更新失败：{err}",
            "Lock screen update failed: {err}",
            "ロック画面の更新に失敗しました：{err}"
        )
        .into()
    })
}

const SINGLE_COOLDOWN: usize = 10;

struct Worker {
    recent: VecDeque<Option<PathBuf>>,
    catalog: Catalog,
    history: catalog::History,
    cache: Thumbnails,
    disabled_paths: Vec<PathBuf>,
    unreadable: HashSet<PathBuf>,
    composition: Option<Arc<Composition>>,
    settings: Settings,
    data: PathBuf,
    stop: Arc<AtomicBool>,
    output: OutputQueue,
}

impl Worker {
    fn new(
        data: PathBuf,
        settings: Settings,
        stop: Arc<AtomicBool>,
        events: Sender<Event>,
    ) -> Self {
        let history = catalog::History::open(&data);
        let recent = history
            .batches
            .iter()
            .rev()
            .take(SINGLE_COOLDOWN)
            .map(|batch| match batch.paths.as_slice() {
                [path] => Some(path.clone()),
                _ => None,
            })
            .collect();
        Self {
            catalog: Catalog::open(&data),
            history,
            recent,
            cache: Thumbnails::new(),
            disabled_paths: Vec::new(),
            unreadable: HashSet::new(),
            composition: None,
            settings,
            stop,
            output: OutputQueue::start(data.clone(), events),
            data,
        }
    }

    fn forget_image(&mut self, path: &Path) -> io::Result<()> {
        if let Some(composition) = &mut self.composition {
            Arc::make_mut(composition).mark_missing(path);
        }
        self.catalog.assets.retain(|asset| asset.path != path);
        self.cache.clear();
        for batch in &mut self.history.batches {
            batch.paths.retain(|p| p != path);
        }
        self.history.batches.retain(|batch| !batch.paths.is_empty());
        self.history.save(&self.data)
    }

    fn run(&mut self, task: Task, events: &Sender<Event>) -> bool {
        let preferences_only = matches!(task, Task::SavePreferences(_));
        match task {
            Task::Recycle(path) => {
                let status = match platform::recycle_image(&path) {
                    Ok(()) => {
                        let mut status = tr!(
                            "图片已移入回收站",
                            "Image moved to Recycle Bin",
                            "画像をごみ箱に移動しました"
                        )
                        .to_string();
                        append_write_error(
                            &mut status,
                            tr!("历史记录", "History", "履歴"),
                            self.forget_image(&path),
                        );
                        if events.send(Event::Recycled(path)).is_err() {
                            return false;
                        }
                        status
                    }
                    Err(error) => tr_format!(
                        "移入回收站失败：{error}",
                        "Could not recycle image: {error}",
                        "ごみ箱に移動できません：{error}"
                    ),
                };
                events.send(Event::Finished(status)).is_ok()
            }
            Task::Scan {
                settings,
                seed,
                browse,
            } => {
                let Some(index_write) = self.scan(&settings, events) else {
                    return self.scan_cancelled(events);
                };
                self.update_settings(settings);
                let settings_write = self.save_settings();
                let _ = events.send(Event::Progress(
                    tr!(
                        "正在生成预览…",
                        "Generating preview…",
                        "プレビューを生成中…"
                    )
                    .into(),
                ));
                let mut preview = self.preview(seed);
                if browse.is_some() && !self.stopped() {
                    let _ = events.send(Event::Progress(
                        tr!(
                            "正在读取缩略图…",
                            "Loading thumbnails…",
                            "サムネイルを読み込み中…"
                        )
                        .into(),
                    ));
                }
                let library = self.library(browse.as_ref());
                let library = if self.stopped() {
                    self.library(None)
                } else {
                    library
                };
                if let Event::Preview { status, .. } = &mut preview {
                    if self.stopped() {
                        *status = read_cancelled().into();
                    }
                    append_write_error(
                        status,
                        tr!("图片索引", "Image index", "画像インデックス"),
                        index_write,
                    );
                    append_write_error(status, tr!("设置", "Settings", "設定"), settings_write);
                }
                let output = self.prepare_output(None, events);
                let sent = events.send(library).is_ok() && events.send(preview).is_ok();
                self.output.submit(output);
                sent
            }
            Task::Browse(browse) => {
                let library = self.library(Some(&browse));
                if self.stopped() {
                    return events
                        .send(Event::Finished(read_cancelled().into()))
                        .is_ok();
                }
                events.send(library).is_ok()
                    && events
                        .send(Event::Finished(tr!("就绪", "Ready", "準備完了").into()))
                        .is_ok()
            }
            Task::History { page, query } => {
                let query = query.trim().to_lowercase();
                let pages = self.history.pages(PAGE_SIZE, &query);
                let pages_count = pages.len();
                let page = page.min(pages_count.saturating_sub(1));
                let batches = pages
                    .into_iter()
                    .nth(page)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|batch| {
                        let photos = batch
                            .paths
                            .iter()
                            .filter(|path| catalog::matches_filename(path, &query))
                            .map(|path| {
                                let name = path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                let pixels = self
                                    .cache
                                    .get_path(path, 225)
                                    .ok()
                                    .map(|pixels| (*pixels).clone());
                                Photo {
                                    path: path.clone(),
                                    name,
                                    excluded: false,
                                    excluded_by_folder: false,
                                    pixels,
                                }
                            })
                            .collect();
                        HistoryPageBatch {
                            generated_at: batch.generated_at,
                            source: batch.source,
                            paths: batch.paths,
                            photos,
                        }
                    })
                    .collect();
                events
                    .send(Event::History {
                        batches,
                        page,
                        pages: pages_count,
                        filtered: !query.is_empty(),
                    })
                    .is_ok()
                    && events
                        .send(Event::Finished(tr!("就绪", "Ready", "準備完了").into()))
                        .is_ok()
            }
            Task::Generate {
                settings,
                seed,
                browse,
                source,
            } => {
                self.update_settings(settings);
                let settings_write = self.save_settings();
                let mut preview = self.preview(seed);
                let history_write = if matches!(&preview, Event::Preview { image: Some(_), .. }) {
                    self.record_history(source)
                } else {
                    Ok(())
                };
                if let Event::Preview { status, .. } = &mut preview {
                    append_write_error(status, tr!("历史记录", "History", "履歴"), history_write);
                    append_write_error(status, tr!("设置", "Settings", "設定"), settings_write);
                }
                let output = self.prepare_output(None, events);
                let sent = events.send(self.library(browse.as_ref())).is_ok()
                    && events.send(preview).is_ok();
                self.output.submit(output);
                sent
            }
            Task::ReplayHistory { paths, seed } => {
                let mut preview = match self.replay_history(paths, seed) {
                    Ok(preview) => preview,
                    Err(status) => return events.send(Event::Finished(status)).is_ok(),
                };
                if let Event::Preview { status, .. } = &mut preview {
                    append_write_error(
                        status,
                        tr!("历史记录", "History", "履歴"),
                        self.record_history(GenerationSource::Manual),
                    );
                }
                let output = self.prepare_output(None, events);
                let sent = events.send(preview).is_ok();
                self.output.submit(output);
                sent
            }
            Task::Store(settings) | Task::SavePreferences(settings) => {
                let output_changed = settings.sync_lock_screen != self.settings.sync_lock_screen
                    || settings.current_output != self.settings.current_output
                    || (!preferences_only
                        && settings.current_output.directory.is_some()
                        && settings.format != self.settings.format);
                if preferences_only {
                    self.settings.close_to_tray = settings.close_to_tray;
                    self.settings.compress_copy = settings.compress_copy;
                    self.settings.copy_limit_mb = settings.copy_limit_mb;
                    self.settings.schedule = settings.schedule;
                    self.settings.random_schedule = settings.random_schedule;
                    self.settings.current_output = settings.current_output;
                    self.settings.sync_lock_screen = settings.sync_lock_screen;
                    self.settings.hotkey = settings.hotkey;
                } else {
                    self.update_settings(settings);
                }
                let result = self
                    .save_settings()
                    .and_then(|_| {
                        if self.settings.random_schedule.output.directory.is_none()
                            && current_output::has_files(&self.data.join("random"))
                        {
                            current_output::clear(&self.data.join("random"))
                        } else {
                            Ok(())
                        }
                    })
                    .map_err(|error| write_error(tr!("设置", "Settings", "設定"), &error));
                let output = if output_changed {
                    self.prepare_output(None, events)
                } else {
                    None
                };
                let sent = if preferences_only {
                    events.send(Event::PreferencesSaved(result)).is_ok()
                } else {
                    let status = result.err().unwrap_or_else(|| {
                        tr!("设置已保存", "Settings saved", "設定を保存しました").into()
                    });
                    events.send(self.library(None)).is_ok()
                        && events.send(Event::Finished(status)).is_ok()
                };
                self.output.submit(output);
                sent
            }
            Task::Release => {
                self.cache.clear();
                self.catalog.release_index();
                #[cfg(windows)]
                platform::release_heap_cache();
                true
            }
            Task::Redraw => events
                .send(self.render_preview(
                    tr!("预览已恢复", "Preview restored", "プレビューを復元しました").into(),
                ))
                .is_ok(),
            Task::Scheduled {
                independent,
                settings,
                seed,
                preview,
                browse,
            } => {
                let Some(index_write) = self.scan(&settings, events) else {
                    return self.scan_cancelled(events);
                };
                self.update_settings(settings);
                let _ = events.send(Event::Progress(
                    tr!(
                        "正在定时生成壁纸…",
                        "Generating scheduled wallpaper…",
                        "壁紙を定期生成中…"
                    )
                    .into(),
                ));
                let (mut status, rendered) = self.scheduled(seed, independent);
                let history_write = if rendered.is_some() {
                    self.record_history(GenerationSource::Scheduled)
                } else {
                    Ok(())
                };
                append_write_error(
                    &mut status,
                    tr!("历史记录", "History", "履歴"),
                    history_write,
                );
                append_write_error(
                    &mut status,
                    tr!("图片索引", "Image index", "画像インデックス"),
                    index_write,
                );
                let output =
                    rendered.and_then(|rendered| self.prepare_output(Some(rendered), events));
                let sent = if preview && !independent {
                    let library = self.library(browse.as_ref());
                    let library = if self.stopped() {
                        self.library(None)
                    } else {
                        library
                    };
                    events.send(library).is_ok() && events.send(self.render_preview(status)).is_ok()
                } else {
                    events.send(Event::Scheduled(status)).is_ok()
                };
                self.output.submit(output);
                sent
            }
            Task::Export(path, format) => {
                let status = self
                    .export(&path, Some(format))
                    .map(|()| {
                        tr_format!(
                            "已导出 {}",
                            "Exported {}",
                            "{} を書き出しました",
                            path.file_name().unwrap_or_default().to_string_lossy()
                        )
                    })
                    .unwrap_or_else(|error| {
                        tr_format!(
                            "导出失败 · {error}",
                            "Export failed · {error}",
                            "書き出しに失敗しました · {error}"
                        )
                    });
                events.send(Event::Finished(status)).is_ok()
            }
            Task::Apply => {
                let path = self.data.join("desktop.bmp");
                let status = self
                    .export(&path, None)
                    .and_then(|()| {
                        platform::apply_wallpaper(&path).map_err(|error| error.to_string())
                    })
                    .map(|()| {
                        tr!(
                            "已设为 Windows 桌面壁纸",
                            "Set as Windows wallpaper",
                            "Windows の壁紙に設定しました"
                        )
                        .to_owned()
                    })
                    .unwrap_or_else(|error| {
                        tr_format!(
                            "设置壁纸失败 · {error}",
                            "Cannot set wallpaper · {error}",
                            "壁紙を設定できません · {error}"
                        )
                    });
                events.send(Event::Finished(status)).is_ok()
            }
            Task::UpdateChecked(at) => {
                self.settings.last_update_check = Some(at);
                let _ = self.save_settings();
                true
            }
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn update_settings(&mut self, settings: Settings) {
        // The catalog uses canonical paths, including for overlapping sources.
        self.disabled_paths = settings
            .disabled_folders
            .iter()
            .filter_map(|folder| folder.canonicalize().ok())
            .collect();
        self.settings = settings;
    }

    fn record_history(&mut self, source: GenerationSource) -> io::Result<()> {
        let Some(composition) = &self.composition else {
            return Ok(());
        };
        let paths = composition.source_paths().map(Path::to_owned).collect();
        self.record_paths(source, paths)
    }

    fn record_paths(&mut self, source: GenerationSource, paths: Vec<PathBuf>) -> io::Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let generated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.history.record(generated_at, source, paths);
        self.history.save(&self.data)
    }

    fn excluded_by_folder(disabled_paths: &[PathBuf], path: &Path) -> bool {
        disabled_paths.iter().any(|folder| path.starts_with(folder))
    }

    fn is_excluded(&self, path: &Path) -> bool {
        self.settings.excluded.contains(path)
            || Self::excluded_by_folder(&self.disabled_paths, path)
    }

    fn is_ready(&self, path: &Path) -> bool {
        !self.is_excluded(path) && !self.unreadable.contains(path)
    }

    fn scan(&mut self, settings: &Settings, events: &Sender<Event>) -> Option<io::Result<()>> {
        let mut last_update = Instant::now();
        let generated_files: HashSet<_> = current_output::paths(&self.data)
            .into_iter()
            .chain(current_output::paths(&self.data.join("random")))
            .collect();
        let destination = &self.output.destination;
        let result = self.catalog.scan(
            &settings.sources,
            |path| settings.recursive ^ settings.recursion_exceptions.contains(path),
            |path| {
                generated_files.contains(path)
                    || current_output::generated_parent(path).is_some_and(|parent| {
                        destination.lock().unwrap().as_deref() == Some(parent)
                    })
            },
            &self.stop,
            |count| {
                if last_update.elapsed() >= Duration::from_millis(150) {
                    let _ = events.send(Event::Progress(tr_format!(
                        "正在读取图片… 已检查 {count} 项",
                        "Loading images… {count} items checked",
                        "画像を読み込み中… {count} 件確認済み"
                    )));
                    last_update = Instant::now();
                }
            },
        );
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::Interrupted)
            && self.stopped()
        {
            return None;
        }
        self.unreadable.clear();
        Some(result)
    }

    fn scan_cancelled(&self, events: &Sender<Event>) -> bool {
        events
            .send(Event::ScanCancelled {
                sources: self.settings.sources.clone(),
                disabled_folders: self.settings.disabled_folders.clone(),
                recursive: self.settings.recursive,
                recursion_exceptions: self.settings.recursion_exceptions.clone(),
            })
            .is_ok()
    }

    fn save_settings(&self) -> std::io::Result<()> {
        catalog::write_json(&self.data.join("settings.json"), &self.settings)
    }

    fn prepare_output(
        &mut self,
        rendered: Option<RgbImage>,
        events: &Sender<Event>,
    ) -> Option<OutputJob> {
        let options = &self.settings.current_output;
        let enabled = options.directory.is_some() || self.settings.sync_lock_screen;
        let was_enabled = std::mem::replace(&mut self.output.enabled, enabled);
        if !enabled && !was_enabled && !current_output::has_files(&self.data) {
            return None;
        }
        let cancelled = Arc::new(AtomicBool::new(false));
        if let Some(previous) = self.output.last_job.replace(Arc::clone(&cancelled)) {
            previous.store(true, Ordering::Relaxed);
        }
        self.output.next_id += 1;
        let id = self.output.next_id;
        let _ = events.send(Event::OutputPending(id));
        Some(OutputJob {
            lock_screen: self.settings.sync_lock_screen,
            id,
            options: options.clone(),
            format: self.settings.format,
            composition: self.composition.clone(),
            rendered,
            cancelled,
        })
    }

    fn library(&mut self, browse: Option<&Browse>) -> Event {
        let total = self.catalog.assets.len();
        let ready = self
            .catalog
            .assets
            .iter()
            .filter(|asset| self.is_ready(&asset.path))
            .count();
        let excluded_by_folder = |path: &Path| Self::excluded_by_folder(&self.disabled_paths, path);
        let individually_excluded = &self.settings.excluded;
        let matching: Vec<_> = browse
            .map(|browse| {
                let query = browse.query.trim().to_lowercase();
                self.catalog
                    .assets
                    .iter()
                    .filter(|asset| {
                        browse.exclusion.matches(
                            individually_excluded.contains(&asset.path)
                                || excluded_by_folder(&asset.path),
                        ) && catalog::matches_filename(&asset.path, &query)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let matched = matching.len();
        let page_size = browse
            .and_then(|browse| browse.page_size)
            .unwrap_or(PAGE_SIZE);
        let pages = matched.div_ceil(page_size);
        let page = browse.map_or(0, |browse| browse.page.min(pages.saturating_sub(1)));
        let photos = matching
            .into_iter()
            .skip(page * page_size)
            .take(page_size)
            .take_while(|_| !self.stop.load(Ordering::Relaxed))
            .map(|asset| {
                let excluded_by_folder = excluded_by_folder(&asset.path);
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
                    excluded: excluded_by_folder || individually_excluded.contains(&asset.path),
                    excluded_by_folder,
                    pixels,
                }
            })
            .collect();
        Event::Library {
            photos,
            page,
            page_size,
            pages,
            total,
            matched,
            ready,
            skipped: self.catalog.skipped + self.unreadable.len(),
        }
    }

    fn accept_composition(&mut self, composition: Composition) {
        self.remember(&composition);
        self.composition = Some(Arc::new(composition));
    }

    fn remember(&mut self, composition: &Composition) {
        let single = (composition.counts().0 == 1)
            .then(|| composition.source_paths().next().unwrap().to_owned());
        self.recent.push_front(single);
        self.recent.truncate(SINGLE_COOLDOWN);
    }

    fn random_composition(&self, seed: u64) -> Result<Option<Composition>, &'static str> {
        let options = self.settings.options;
        let mut deferred = Vec::new();
        let mut assets = Vec::new();
        for asset in self
            .catalog
            .assets
            .iter()
            .filter(|a| self.is_ready(&a.path))
        {
            if let Some(age) = self
                .recent
                .iter()
                .position(|p| p.as_ref() == Some(&asset.path))
            {
                deferred.push((age, asset));
            } else {
                assets.push(asset);
            }
        }
        if assets.is_empty() && deferred.is_empty() {
            return Ok(None);
        }
        // Older singles return first, only when the remaining pool cannot serve the request.
        deferred.sort_unstable_by_key(|&(age, _)| age);
        loop {
            let result = Composition::create(&assets, options, seed);
            if deferred.is_empty()
                || result
                    .as_ref()
                    .is_ok_and(|c| c.counts().0 == 1 || assets.len() >= options.minimum_count)
            {
                return result.map(Some);
            }
            assets.push(deferred.pop().unwrap().1);
        }
    }

    fn preview(&mut self, seed: u64) -> Event {
        self.composition = None;
        let mut status = if self.settings.sources.is_empty() {
            tr!(
                "请添加图片来源",
                "Add an image source",
                "画像ソースを追加してください"
            )
        } else {
            tr!(
                "没有可用于拼贴的图片",
                "No images available for a collage",
                "コラージュに使用できる画像がありません"
            )
        }
        .to_owned();
        let mut image = None;
        let mut tiles = Vec::new();
        let (mut count, mut portraits) = (0, 0);
        for _ in 0..=12 {
            if self.stopped() {
                break;
            }
            let composition = match self.random_composition(seed) {
                Ok(None) => break,
                Ok(Some(value)) => value,
                Err(message) => {
                    status = message.into();
                    break;
                }
            };
            match composition.render(Some(&mut self.cache), Some(&self.stop)) {
                Ok(rendered) => {
                    (count, portraits) = composition.counts();
                    image = Some(rendered);
                    tiles = composition.preview_tiles();
                    self.accept_composition(composition);
                    status =
                        tr!("预览已更新", "Preview updated", "プレビューを更新しました").into();
                    break;
                }
                Err(_) if self.stopped() => break,
                Err(error) => {
                    self.unreadable.insert(error.path);
                    status = error.message;
                }
            }
        }
        if self.stopped() {
            status = read_cancelled().into();
        }
        let skipped = self.unreadable.len() + self.catalog.skipped;
        if skipped > 0 {
            status.push_str(&tr_format!(
                " · 跳过 {skipped} 项",
                " · Skipped: {skipped}",
                " · {skipped} 件スキップ"
            ));
        }
        Event::Preview {
            image,
            tiles,
            count,
            portraits,
            status,
        }
    }

    fn replay_history(&mut self, paths: Vec<PathBuf>, seed: u64) -> Result<Event, String> {
        let assets = paths
            .into_iter()
            .map(|path| {
                Asset::from_path(path.clone()).map_err(|error| {
                    let name = path
                        .file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy();
                    tr_format!(
                        "无法重新拼贴：无法读取 {name} · {error}",
                        "Cannot rebuild collage. Cannot read {name} · {error}",
                        "再作成できません。{name} を読み込めません · {error}"
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let assets: Vec<_> = assets.iter().collect();
        let options = Options {
            minimum_count: assets.len(),
            maximum_count: assets.len(),
            ..self.settings.options
        };
        let composition = Composition::replay(&assets, options, seed)
            .ok()
            .filter(|composition| composition.counts().0 == assets.len())
            .ok_or_else(|| {
                tr!(
                    "无法用整组图片拼贴，请调整画布尺寸或间距",
                    "Group does not fit. Adjust canvas size or spacing.",
                    "全画像が収まりません。サイズまたは間隔を調整してください"
                )
                .to_owned()
            })?;
        let image = composition
            .render(Some(&mut self.cache), Some(&self.stop))
            .map_err(|error| error.message)?;
        let (count, portraits) = composition.counts();
        let tiles = composition.preview_tiles();
        self.accept_composition(composition);
        Ok(Event::Preview {
            image: Some(image),
            tiles,
            count,
            portraits,
            status: tr!(
                "已重新拼贴历史图片",
                "Collage rebuilt from history",
                "履歴から再作成しました"
            )
            .into(),
        })
    }

    fn render_preview(&mut self, mut status: String) -> Event {
        let mut image = None;
        let mut tiles = Vec::new();
        let (mut count, mut portraits) = (0, 0);
        if let Some(composition) = &self.composition {
            match composition.render(Some(&mut self.cache), Some(&self.stop)) {
                Ok(rendered) => {
                    image = Some(rendered);
                    (count, portraits) = composition.counts();
                    tiles = composition.preview_tiles();
                }
                Err(error) => status = format!("{status} · {}", error.message),
            }
        }
        if self.stopped() {
            status = read_cancelled().into();
        }
        Event::Preview {
            image,
            tiles,
            count,
            portraits,
            status,
        }
    }

    fn scheduled(&mut self, seed: u64, independent: bool) -> (String, Option<RgbImage>) {
        let (enabled, ready, _) = self.settings.schedule_state(independent);
        if !enabled {
            return (
                tr!(
                    "定时生成未启用",
                    "Scheduled generation is off",
                    "定期生成は無効です"
                )
                .into(),
                None,
            );
        }
        if !ready {
            return (
                tr!(
                    "定时任务需要选择输出方式",
                    "Choose an output method for scheduled generation",
                    "定期生成の出力方法を選択してください"
                )
                .into(),
                None,
            );
        }
        let mut error = tr!(
            "当前没有可用于定时拼贴的图片",
            "No images for scheduled generation",
            "定期生成に使用できる画像がありません"
        )
        .to_owned();
        for _ in 0..=12 {
            if self.stopped() {
                return (read_cancelled().into(), None);
            }
            let composition = match self.random_composition(seed) {
                Ok(None) => break,
                Ok(Some(value)) => value,
                Err(message) => return (message.into(), None),
            };
            let full = match composition.render(None, Some(&self.stop)) {
                _ if self.stopped() => return (read_cancelled().into(), None),
                Ok(full) => full,
                Err(failed) => {
                    self.unreadable.insert(failed.path);
                    error = failed.message;
                    continue;
                }
            };
            if independent {
                let output = self.settings.random_schedule.output.clone();
                let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                    let Some(directory) = output.directory else {
                        return Ok(());
                    };
                    let directory = directory.canonicalize()?;
                    let data = self.data.join("random");
                    current_output::clear(&data)?;
                    current_output::publish(
                        &data,
                        &directory,
                        &full,
                        self.settings.format,
                        output.mode,
                        true,
                        composition
                            .source_paths()
                            .filter(|_| output.include_sources),
                    )
                })();
                let lock = self
                    .settings
                    .random_schedule
                    .lock_screen
                    .then(|| sync_lock_screen(&full));
                let files = self.settings.random_schedule.output.directory.is_some();
                let mut outcomes = Vec::new();
                if let Err(err) = &result {
                    outcomes.push(tr_format!(
                        "定时随机输出失败：{err}",
                        "Random output failed: {err}",
                        "ランダム出力失敗：{err}"
                    ));
                } else if files {
                    outcomes.push(
                        tr!(
                            "定时随机已输出",
                            "Random collage exported",
                            "ランダム出力完了"
                        )
                        .to_owned(),
                    );
                }
                if let Some(update) = &lock {
                    outcomes.push(match update {
                        Ok(()) => tr!(
                            "锁屏已更新",
                            "Lock screen updated",
                            "ロック画面を更新しました"
                        )
                        .to_owned(),
                        Err(err) => err.to_string(),
                    });
                }
                let mut status = outcomes.join(" · ");
                if !(files && result.is_ok() || matches!(lock, Some(Ok(())))) {
                    return (status, None);
                }
                self.remember(&composition);
                append_write_error(
                    &mut status,
                    tr!("历史记录", "History", "履歴"),
                    self.record_paths(
                        GenerationSource::RandomSchedule,
                        composition.source_paths().map(Path::to_owned).collect(),
                    ),
                );
                return (status, None);
            }
            self.accept_composition(composition);
            let schedule = &self.settings.schedule;
            let mut outcomes = Vec::new();
            if schedule.apply {
                let path = self.data.join("desktop.bmp");
                let result = fs::create_dir_all(&self.data)
                    .map_err(|err| err.to_string())
                    .and_then(|_| {
                        render::save_desktop_bitmap(&full, &path).map_err(|err| err.to_string())
                    })
                    .and_then(|_| platform::apply_wallpaper(&path).map_err(|err| err.to_string()));
                outcomes.push(result.map_or_else(
                    |err| {
                        tr_format!(
                            "更换失败：{err}",
                            "Wallpaper change failed: {err}",
                            "壁紙の変更に失敗しました：{err}"
                        )
                    },
                    |_| tr!("已更换壁纸", "Wallpaper changed", "壁紙を変更しました").into(),
                ));
            }
            if let Some(directory) = &schedule.directory {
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
                    |err| {
                        tr_format!(
                            "自动保存失败：{err}",
                            "Auto-save failed: {err}",
                            "自動保存に失敗しました：{err}"
                        )
                    },
                    |_| tr!("已自动保存", "Saved automatically", "自動保存しました").into(),
                ));
            }
            return (outcomes.join(" · "), Some(full));
        }
        (
            tr_format!(
                "定时生成失败 · {error}",
                "Scheduled generation failed · {error}",
                "定期生成に失敗しました · {error}"
            ),
            None,
        )
    }

    fn export(&self, path: &Path, format: Option<Format>) -> Result<(), String> {
        let composition = self.composition.as_ref().ok_or(tr!(
            "当前没有可导出的拼贴",
            "No collage to export",
            "書き出せるコラージュがありません"
        ))?;
        if let Ok(existing) = path.canonicalize()
            && self
                .catalog
                .assets
                .iter()
                .any(|asset| asset.path == existing)
        {
            return Err(tr!(
                "请选择其他文件名，以保留源图片",
                "Choose another file name to preserve the original",
                "元画像を保護するため別のファイル名を選択してください"
            )
            .into());
        }
        if path
            .canonicalize()
            .is_ok_and(|existing| current_output::paths(&self.data).contains(&existing))
        {
            return Err(tr!(
                "请选择其他文件名，以保留当前壁纸输出",
                "Choose another file name to preserve the current wallpaper output",
                "現在の壁紙の出力を保護するため別のファイル名を選択してください"
            )
            .into());
        }
        let full = composition
            .render(None, None)
            .map_err(|error| error.message)?;
        if let Some(format) = format {
            render::save(&full, path, format).map_err(|error| error.to_string())
        } else {
            fs::create_dir_all(&self.data).map_err(|error| error.to_string())?;
            render::save_desktop_bitmap(&full, path).map_err(|error| error.to_string())
        }
    }
}

fn write_error(label: &str, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::PermissionDenied {
        tr_format!(
            "{label}写入失败（拒绝访问）",
            "{label} could not be saved (access denied)",
            "{label}を保存できません（アクセス拒否）"
        )
    } else {
        tr_format!(
            "{label}写入失败（{error}）",
            "{label} could not be saved ({error})",
            "{label}を保存できません（{error}）"
        )
    }
}

fn append_write_error(status: &mut String, label: &str, result: io::Result<()>) {
    if let Err(error) = result {
        status.push_str(" · ");
        status.push_str(&write_error(label, &error));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::catalog::History;
    use image::{ImageEncoder, Rgb, RgbImage, codecs::jpeg::JpegEncoder};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn test_directory(prefix: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "wallpaper-{prefix}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn preference_saves_are_ordered_and_do_not_refresh_the_library() {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data = std::env::temp_dir().join(format!("wallpaper-prefs-{id}"));
        let (tasks, events, _) = start(data.clone(), Settings::default());
        for minutes in [15, 30, 45] {
            let mut settings = Settings::default();
            settings.schedule.minutes = minutes;
            settings.close_to_tray = true;
            settings.compress_copy = true;
            settings.copy_limit_mb = 12;
            settings.hotkey = "Ctrl+Alt+W".into();
            tasks.send(Task::SavePreferences(settings)).unwrap();
        }
        for _ in 0..3 {
            assert!(matches!(
                events.recv_timeout(Duration::from_secs(5)).unwrap(),
                Event::PreferencesSaved(Ok(()))
            ));
        }
        let file = data.join("settings.json");
        let saved: Settings = catalog::read_json(&file).unwrap();
        assert_eq!(saved.schedule.minutes, 45);
        assert!(saved.close_to_tray);
        assert!(saved.compress_copy);
        assert_eq!(saved.copy_limit_mb, 12);
        assert_eq!(saved.hotkey, "Ctrl+Alt+W");

        // A regular file cannot serve as the settings directory.
        let (tasks, events, _) = start(file, Settings::default());
        tasks.send(Task::SavePreferences(saved)).unwrap();
        assert!(matches!(
            events.recv_timeout(Duration::from_secs(5)).unwrap(),
            Event::PreferencesSaved(Err(_))
        ));
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn preview_and_library_remain_available_while_only_the_latest_output_is_written() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("wallpaper-output-{}-{unique}", std::process::id()));
        let output = directory.join("output");
        fs::create_dir_all(&output).unwrap();
        let source = directory.join("original.png");
        RgbImage::from_pixel(480, 270, Rgb([70, 140, 210]))
            .save(&source)
            .unwrap();
        let mut settings = Settings {
            sources: vec![source],
            current_output: CurrentOutput {
                directory: Some(output.clone()),
                ..CurrentOutput::default()
            },
            options: Options {
                width: 480,
                height: 270,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        let (events, results) = channel();
        let mut worker = Worker::new(
            directory.join("data"),
            settings.clone(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );
        let destination = Arc::clone(&worker.output.destination);
        let pause_publication = destination.lock().unwrap();
        let receive = || loop {
            let event = results.recv_timeout(Duration::from_secs(10)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };

        worker.run(
            Task::Scan {
                settings: settings.clone(),
                seed: 1,
                browse: None,
            },
            &events,
        );
        assert!(matches!(receive(), Event::OutputPending(1)));
        assert!(matches!(receive(), Event::Library { total: 1, .. }));
        assert!(matches!(receive(), Event::Preview { image: Some(_), .. }));
        assert!(fs::read_dir(&output).unwrap().next().is_none());

        worker.run(Task::Browse(Browse::default()), &events);
        assert!(
            matches!(receive(), Event::Library { photos, .. } if photos.len() == 1 && photos[0].pixels.is_some())
        );
        assert!(matches!(receive(), Event::Finished(_)));

        settings.format = Format::Jpeg;
        worker.run(
            Task::Generate {
                settings,
                seed: 2,
                browse: None,
                source: GenerationSource::Manual,
            },
            &events,
        );
        assert!(matches!(receive(), Event::OutputPending(2)));
        assert!(matches!(receive(), Event::Library { .. }));
        assert!(matches!(receive(), Event::Preview { image: Some(_), .. }));
        drop(pause_publication);

        assert!(matches!(
            receive(),
            Event::OutputFinished { id: 2, error: None }
        ));
        assert!(output.join("wallpaper-collage-current.jpg").is_file());
        assert_eq!(fs::read_dir(output).unwrap().count(), 1);
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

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
        let portrait = nested.join("portrait.JPG");
        let mut jpeg = JpegEncoder::new(fs::File::create(&portrait).unwrap());
        // EXIF orientation 6 rotates the landscape JPEG into a portrait.
        jpeg.set_exif_metadata(
            b"II\x2a\x00\x08\x00\x00\x00\x01\x00\x12\x01\x03\x00\x01\x00\x00\x00\x06\x00\x00\x00\x00\x00\x00\x00"
                .to_vec(),
        )
        .unwrap();
        jpeg.encode_image(&RgbImage::from_pixel(120, 80, Rgb([240, 100, 40])))
            .unwrap();
        drop(jpeg);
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
        let (tasks, events, stop) = start(directory.join("data"), settings.clone());
        let receive = || loop {
            let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };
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

        stop.store(true, Ordering::Relaxed);
        let mut changed = settings.clone();
        changed.sources.clear();
        changed.recursive = false;
        tasks
            .send(Task::Scan {
                settings: changed,
                seed: 42,
                browse: None,
            })
            .unwrap();
        assert!(matches!(
            receive(),
            Event::ScanCancelled { sources, recursive: true, .. } if sources == settings.sources
        ));
        stop.store(false, Ordering::Relaxed);
        tasks.send(Task::Browse(Browse::default())).unwrap();
        assert!(matches!(receive(), Event::Library { total: 2, .. }));
        assert!(matches!(receive(), Event::Finished(_)));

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
                independent: false,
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
                independent: false,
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
                    page_size: None,
                    query: "PORTRAIT".into(),
                    exclusion: ExclusionFilter::Excluded,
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

    #[test]
    fn per_source_recursion_survives_settings_round_trip() {
        let root = std::env::temp_dir().join(format!(
            "wallpaper-recursion-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let a = root.join("a");
        let b = root.join("b");
        for folder in [&a, &b] {
            fs::create_dir_all(folder.join("nested")).unwrap();
            for name in ["top.bmp", "nested/sub.bmp"] {
                RgbImage::new(64, 48).save(folder.join(name)).unwrap();
            }
        }
        let settings = Settings {
            sources: vec![a.clone(), b.clone()],
            recursion_exceptions: HashSet::from([a.clone()]),
            ..Settings::default()
        };
        let mut settings: Settings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        let (events, _receiver) = channel();
        let mut worker = Worker::new(
            root.join("data"),
            settings.clone(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );
        for (default, included) in [(true, b), (false, a)] {
            settings.recursive = default;
            worker.scan(&settings, &events).unwrap().unwrap();
            assert_eq!(worker.catalog.assets.len(), 3);
            let child = included.join("nested/sub.bmp").canonicalize().unwrap();
            assert!(
                worker
                    .catalog
                    .assets
                    .iter()
                    .any(|asset| asset.path == child)
            );
        }
        drop(worker);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disabling_a_folder_preserves_its_index_and_filters_nested_photos() {
        let directory = std::env::temp_dir().join(format!(
            "wallpaper-disabled-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let source = directory.join("source");
        let folder = source.join("album");
        let manual = folder.join("manual.bmp");
        let nested = folder.join("nested/child.bmp");
        let keep = source.join("album-copy/keep.bmp");
        for path in [&manual, &nested, &keep] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            RgbImage::from_pixel(320, 240, Rgb([20, 100, 130]))
                .save(path)
                .unwrap();
        }
        let mut settings = Settings {
            sources: vec![source, folder.clone()],
            excluded: HashSet::from([manual.canonicalize().unwrap()]),
            options: Options {
                width: 320,
                height: 240,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        let data = directory.join("data");
        let (tasks, events, _) = start(data.clone(), settings.clone());
        let receive = || loop {
            let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };
        let library = |ready, matched| match receive() {
            Event::Library {
                total: 3,
                ready: actual_ready,
                matched: actual_matched,
                photos,
                ..
            } => {
                assert_eq!(actual_ready, ready);
                assert_eq!(actual_matched, matched);
                photos
            }
            _ => panic!("expected three indexed photos"),
        };
        tasks
            .send(Task::Scan {
                settings: settings.clone(),
                seed: 42,
                browse: None,
            })
            .unwrap();
        library(2, 0);
        assert!(matches!(receive(), Event::Preview { image: Some(_), .. }));
        let index = data.join(catalog::METADATA_FILENAME);
        let index_before = fs::read(&index).unwrap();
        let modified_before = index.metadata().unwrap().modified().unwrap();

        settings.disabled_folders.insert(folder.clone());
        tasks
            .send(Task::Generate {
                settings: settings.clone(),
                seed: 42,
                browse: Some(Browse::default()),
                source: GenerationSource::PreviewUpdate,
            })
            .unwrap();
        let photos = library(1, 3);
        assert_eq!(
            photos
                .iter()
                .filter(|photo| photo.excluded_by_folder && photo.excluded)
                .count(),
            2
        );
        assert!(photos.iter().all(|photo| photo.pixels.is_some()));
        let keep = keep.canonicalize().unwrap();
        assert!(
            matches!(receive(), Event::Preview { tiles, .. } if tiles.len() == 1 && tiles[0].path == keep)
        );
        let persisted: Settings = catalog::read_json(&data.join("settings.json")).unwrap();
        assert_eq!(persisted.disabled_folders, settings.disabled_folders);
        assert_eq!(fs::read(&index).unwrap(), index_before);
        assert_eq!(
            index.metadata().unwrap().modified().unwrap(),
            modified_before
        );

        for (exclusion, count) in [
            (ExclusionFilter::Excluded, 2),
            (ExclusionFilter::Included, 1),
        ] {
            tasks
                .send(Task::Browse(Browse {
                    exclusion,
                    ..Browse::default()
                }))
                .unwrap();
            let photos = library(1, count);
            assert!(photos.iter().all(|photo| exclusion.matches(photo.excluded)));
            assert!(matches!(receive(), Event::Finished(_)));
        }

        let output = directory.join("output");
        fs::create_dir(&output).unwrap();
        settings.schedule = Schedule {
            enabled: true,
            apply: false,
            directory: Some(output),
            ..Schedule::default()
        };
        tasks
            .send(Task::Scheduled {
                independent: false,
                settings: settings.clone(),
                seed: 42,
                preview: true,
                browse: None,
            })
            .unwrap();
        library(1, 0);
        let Event::Preview { tiles, status, .. } = receive() else {
            panic!("expected scheduled preview");
        };
        assert!(status.starts_with("已自动保存"), "{status}");
        assert!(tiles.len() == 1 && tiles[0].path == keep);
        assert_eq!(fs::read(&index).unwrap(), index_before);

        settings.disabled_folders.remove(&folder);
        tasks
            .send(Task::Generate {
                settings,
                seed: 42,
                browse: Some(Browse {
                    exclusion: ExclusionFilter::Excluded,
                    ..Browse::default()
                }),
                source: GenerationSource::PreviewUpdate,
            })
            .unwrap();
        let photos = library(2, 1);
        assert_eq!(photos[0].path, manual.canonicalize().unwrap());
        assert!(!photos[0].excluded_by_folder);
        assert!(matches!(receive(), Event::Preview { image: Some(_), .. }));
        drop(tasks);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn single_cooldown_covers_both_modes_and_releases_oldest_first() {
        let directory = test_directory("single-cooldown");
        fs::create_dir_all(&directory).unwrap();
        let (events, _results) = channel();
        let mut worker = Worker::new(
            directory.clone(),
            Settings::default(),
            Arc::new(AtomicBool::new(false)),
            events,
        );
        worker.settings.options = Options {
            width: 320,
            height: 240,
            minimum_count: 2,
            maximum_count: 2,
            single_probability: 100,
            ..Options::default()
        };
        for i in 0..3 {
            let path = directory.join(format!("{i}.bmp"));
            RgbImage::new(320, 240).save(&path).unwrap();
            worker.catalog.assets.push(Asset::from_path(path).unwrap());
        }
        let mut singles = Vec::new();
        for probability in [100, 0, 100] {
            worker.settings.options.single_probability = probability;
            worker.settings.options.minimum_count = 1;
            worker.settings.options.maximum_count = if probability == 0 { 1 } else { 2 };
            let c = worker.random_composition(1).unwrap().unwrap();
            let path = c.source_paths().next().unwrap().to_owned();
            assert!(!singles.contains(&path));
            singles.push(path);
            worker.accept_composition(c);
        }
        let next = worker.random_composition(1).unwrap().unwrap();
        assert_eq!(next.source_paths().next().unwrap(), singles[0]);
        worker.settings.options.single_probability = 0;
        worker.settings.options.minimum_count = 2;
        for seed in 0..SINGLE_COOLDOWN {
            let c = worker.random_composition(seed as u64).unwrap().unwrap();
            assert_eq!(c.counts().0, 2);
            assert!(!c.source_paths().any(|p| p == singles[2]));
            worker.accept_composition(c);
        }
        assert!(worker.recent.iter().all(Option::is_none));
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn manual_generation_records_history_for_every_image_use() {
        let directory = test_directory("manual-history");
        let sources = directory.join("sources");
        fs::create_dir_all(&sources).unwrap();
        let original = sources.join("original.bmp");
        RgbImage::from_pixel(480, 270, Rgb([40, 120, 180]))
            .save(&original)
            .unwrap();
        let data = directory.join("data");
        let settings = Settings {
            sources: vec![sources],
            options: Options {
                width: 480,
                height: 270,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        let (events, results) = channel();
        let mut worker = Worker::new(
            data.clone(),
            settings.clone(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );

        assert!(worker.run(
            Task::Scan {
                settings: settings.clone(),
                seed: 1,
                browse: None,
            },
            &events,
        ));
        let mut previewed = false;
        while let Ok(event) = results.try_recv() {
            previewed |= matches!(event, Event::Preview { image: Some(_), .. });
        }
        assert!(previewed);
        assert!(History::open(&data).batches.is_empty());

        for seed in [2, 3] {
            assert!(worker.run(
                Task::Generate {
                    settings: settings.clone(),
                    seed,
                    browse: None,
                    source: GenerationSource::Manual,
                },
                &events,
            ));
            let mut previewed = false;
            while let Ok(event) = results.try_recv() {
                previewed |= matches!(event, Event::Preview { image: Some(_), .. });
            }
            assert!(previewed);
        }

        let canonical = original.canonicalize().unwrap();
        let history = History::open(&data);
        assert_eq!(history.batches.len(), 2);
        for batch in &history.batches {
            assert_eq!(batch.source, GenerationSource::Manual);
            assert_eq!(batch.paths, vec![canonical.clone()]);
            assert!(batch.generated_at > 0);
        }
        worker.settings.options.single_probability = 0;
        assert!(matches!(
            worker.replay_history(vec![canonical], 4),
            Ok(Event::Preview { count: 1, tiles, .. }) if tiles[0].bounds == [0.0, 0.0, 1.0, 1.0]
        ));
        assert!(!data.join("original.bmp").exists());
        assert_eq!(
            fs::read_dir(&data)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.path().extension().is_some_and(|ext| matches!(
                    ext.to_str(),
                    Some("bmp" | "jpg" | "png" | "webp")
                )))
                .count(),
            0
        );
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn lock_screen_preferences_are_exclusive_and_optional() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"random_schedule":{"enabled":true}}"#).unwrap();
        assert!(!settings.sync_lock_screen && !settings.schedule_state(true).1);
        assert!(!settings.set_lock_screen(false, true));
        assert!(!settings.schedule_state(true).1);
        assert!(settings.set_lock_screen(true, true));
        assert!(!settings.sync_lock_screen && settings.schedule_state(true).1);
        assert!(!settings.set_lock_screen(false, false));
        assert!(settings.random_schedule.lock_screen);
        assert!(settings.set_lock_screen(false, true));
        let saved: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(saved.sync_lock_screen && !saved.schedule_state(true).1);
        assert!(saved.random_schedule.enabled);
    }

    #[test]
    fn random_output_must_be_distinct_from_both_wallpaper_folders() {
        let folder = test_directory("output-conflict");
        fs::create_dir_all(&folder).unwrap();
        let mut settings = Settings::default();
        settings.random_schedule.enabled = true;
        settings.random_schedule.output.directory = Some(folder.clone());
        settings.current_output.directory = Some(folder.canonicalize().unwrap());
        assert!(!settings.schedule_state(true).1);
        assert!(settings.conflicts_with(&folder, false));
        settings.current_output.directory = None;
        settings.schedule.directory = Some(folder.clone());
        assert!(settings.random_conflict());
        settings.schedule.directory = Some(folder.join("other"));
        assert!(settings.schedule_state(true).1);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn independent_schedule_shares_cooldown_but_preserves_preview_and_desktop() {
        let directory = test_directory("random-schedule");
        let sources = directory.join("sources");
        let output = directory.join("output");
        fs::create_dir_all(&sources).unwrap();
        fs::create_dir_all(&output).unwrap();
        let original = sources.join("original.bmp");
        RgbImage::from_pixel(480, 270, Rgb([190, 110, 50]))
            .save(&original)
            .unwrap();
        let data = directory.join("data");
        let mut settings = Settings {
            sources: vec![sources.clone()],
            schedule: Schedule {
                enabled: true,
                apply: false,
                directory: Some(output.clone()),
                ..Schedule::default()
            },
            options: Options {
                width: 480,
                height: 270,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        fs::copy(&original, sources.join("second.bmp")).unwrap();
        let (events, _) = channel();
        let mut worker = Worker::new(
            data.clone(),
            settings.clone(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );
        worker.scan(&settings, &events).unwrap().unwrap();
        assert!(worker.scheduled(9, false).1.is_some());
        let preview = worker.composition.clone().unwrap();
        let first = worker.recent[0].clone();
        settings.schedule.enabled = false;
        settings.schedule.directory = None;
        settings.schedule.apply = true;
        settings.random_schedule.enabled = true;
        settings.random_schedule.output.directory = Some(output.clone());
        settings.random_schedule.output.include_sources = true;
        worker.update_settings(settings.clone());
        assert_eq!(worker.scheduled(9, true).0, "定时随机已输出");
        assert_ne!(worker.recent[0], first);
        assert!(Arc::ptr_eq(&preview, worker.composition.as_ref().unwrap()));
        assert!(!data.join("desktop.bmp").exists());
        assert_eq!(
            History::open(&data).batches[0].source,
            GenerationSource::RandomSchedule
        );
        let files = current_output::paths(&data.join("random"));
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|file| file.exists()));
        settings.random_schedule.output.mode = current_output::OutputMode::Copy;
        settings.random_schedule.output.include_sources = false;
        worker.update_settings(settings);
        assert_eq!(worker.scheduled(9, true).0, "定时随机已输出");
        assert_eq!(worker.recent[0], first);
        assert!(!files[1].exists());
        assert!(files[0].exists());
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn background_generation_records_history_without_caching_thumbnails() {
        let directory = test_directory("background-history");
        let sources = directory.join("sources");
        let output = directory.join("output");
        fs::create_dir_all(&sources).unwrap();
        fs::create_dir_all(&output).unwrap();
        let original = sources.join("original.bmp");
        RgbImage::from_pixel(480, 270, Rgb([190, 110, 50]))
            .save(&original)
            .unwrap();
        let data = directory.join("data");
        let settings = Settings {
            sources: vec![sources],
            schedule: Schedule {
                enabled: true,
                apply: false,
                directory: Some(output.clone()),
                ..Schedule::default()
            },
            options: Options {
                width: 480,
                height: 270,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        let (events, results) = channel();
        let mut worker = Worker::new(
            data.clone(),
            settings.clone(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );

        assert!(worker.run(
            Task::Scheduled {
                independent: false,
                settings,
                seed: 9,
                preview: false,
                browse: None,
            },
            &events,
        ));
        let mut status = None;
        while let Ok(event) = results.try_recv() {
            if let Event::Scheduled(value) = event {
                status = Some(value);
            }
        }
        assert_eq!(status.as_deref(), Some("已自动保存"));
        assert_eq!(worker.cache.cached_len(), 0);
        assert!(worker.run(Task::Release, &events));
        assert!(worker.run(Task::Redraw, &events));
        assert!(matches!(
            results.try_recv().unwrap(),
            Event::Preview { image: Some(_), .. }
        ));
        let history = History::open(&data);
        assert_eq!(history.batches.len(), 1);
        assert_eq!(history.batches[0].source, GenerationSource::Scheduled);
        assert_eq!(
            history.batches[0].paths,
            vec![original.canonicalize().unwrap()]
        );
        assert_eq!(fs::read_dir(output).unwrap().count(), 1);
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn recycling_preserves_layout_and_removes_all_history_references_on_reload() {
        let directory = test_directory("recycled");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("test.bmp");
        RgbImage::new(160, 120).save(&path).unwrap();
        let (events, _) = channel();
        let mut worker = Worker::new(
            directory.clone(),
            Settings::default(),
            Arc::new(AtomicBool::new(false)),
            events,
        );
        worker
            .catalog
            .assets
            .push(Asset::from_path(path.clone()).unwrap());
        let layout =
            Composition::replay(&[&worker.catalog.assets[0]], Options::default(), 1).unwrap();
        let bounds = layout.preview_tiles()[0].bounds;
        worker.composition = Some(Arc::new(layout));
        let keep = directory.join("keep.bmp");
        worker.history.record(
            1,
            GenerationSource::Manual,
            vec![path.clone(), keep.clone()],
        );
        worker
            .history
            .record(2, GenerationSource::Manual, vec![path.clone()]);
        fs::remove_file(&path).unwrap();
        worker.forget_image(&path).unwrap();
        assert!(worker.catalog.assets.is_empty());
        let tiles = worker.composition.as_ref().unwrap().preview_tiles();
        assert!(tiles[0].missing);
        assert_eq!(tiles[0].bounds, bounds);
        let history = History::open(&directory);
        assert_eq!(history.batches.len(), 1);
        assert_eq!(history.batches[0].paths, vec![keep]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn history_page_keeps_missing_originals_and_release_clears_shared_cache() {
        let directory = test_directory("history-page");
        fs::create_dir_all(&directory).unwrap();
        let original = directory.join("original.bmp");
        RgbImage::from_pixel(160, 120, Rgb([30, 150, 100]))
            .save(&original)
            .unwrap();
        let missing = directory.join("missing.bmp");
        let (events, results) = channel();
        let mut worker = Worker::new(
            directory.join("data"),
            Settings::default(),
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );
        worker.history.record(
            10,
            GenerationSource::Manual,
            vec![original.clone(), missing.clone()],
        );
        worker
            .history
            .record(20, GenerationSource::Scheduled, vec![original.clone()]);

        assert!(worker.run(
            Task::History {
                page: 0,
                query: String::new()
            },
            &events
        ));
        let event = results.try_recv().unwrap();
        let Event::History {
            batches,
            page,
            pages,
            filtered,
        } = event
        else {
            panic!("expected history page");
        };
        assert_eq!((page, pages), (0, 1));
        assert!(!filtered);
        assert_eq!(batches.len(), 2);
        assert_eq!(batches[0].generated_at, 20);
        assert_eq!(batches[0].source, GenerationSource::Scheduled);
        assert!(batches[0].photos[0].pixels.is_some());
        assert_eq!(batches[1].generated_at, 10);
        assert!(batches[1].photos[0].pixels.is_some());
        assert!(batches[1].photos[1].pixels.is_none());
        assert_eq!(batches[1].photos[1].path, missing);
        assert_eq!(worker.cache.cached_len(), 1);
        assert!(matches!(results.try_recv().unwrap(), Event::Finished(status) if status == "就绪"));

        assert!(worker.run(
            Task::History {
                page: 6,
                query: "  MISSing  ".into()
            },
            &events
        ));
        let Event::History {
            batches,
            page,
            pages,
            filtered,
        } = results.try_recv().unwrap()
        else {
            panic!("expected filtered history");
        };
        assert!(filtered);
        assert_eq!((page, pages), (0, 1));
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].paths, [original, missing.clone()]);
        assert_eq!(batches[0].photos.len(), 1);
        assert_eq!(batches[0].photos[0].path, missing);
        assert!(matches!(results.try_recv().unwrap(), Event::Finished(status) if status == "就绪"));

        assert!(worker.run(
            Task::History {
                page: 0,
                query: "no match".into()
            },
            &events
        ));
        assert!(matches!(
            results.try_recv().unwrap(),
            Event::History { batches, page: 0, pages: 0, filtered: true } if batches.is_empty()
        ));
        assert!(matches!(results.try_recv().unwrap(), Event::Finished(status) if status == "就绪"));

        assert!(worker.run(Task::Release, &events));
        assert_eq!(worker.cache.cached_len(), 0);
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replay_uses_the_whole_batch_and_keeps_the_previous_preview_if_an_original_is_missing() {
        let directory = test_directory("history-replay");
        fs::create_dir_all(&directory).unwrap();
        let first = directory.join("first.bmp");
        let second = directory.join("second.bmp");
        for path in [&first, &second] {
            RgbImage::from_pixel(160, 120, Rgb([30, 150, 100]))
                .save(path)
                .unwrap();
        }
        let settings = Settings {
            excluded: HashSet::from([first.clone()]),
            options: Options {
                width: 480,
                height: 270,
                single_probability: 100,
                ..Options::default()
            },
            ..Settings::default()
        };
        let data = directory.join("data");
        let (events, results) = channel();
        let mut worker = Worker::new(
            data.clone(),
            settings,
            Arc::new(AtomicBool::new(false)),
            events.clone(),
        );
        let paths = vec![first, second.clone()];
        assert!(worker.run(
            Task::ReplayHistory {
                paths: paths.clone(),
                seed: 8
            },
            &events
        ));
        let Event::Preview {
            image: Some(_),
            tiles,
            count: 2,
            ..
        } = results.try_recv().unwrap()
        else {
            panic!("expected both history images on the canvas");
        };
        assert!(
            paths
                .iter()
                .all(|path| tiles.iter().any(|tile| &tile.path == path))
        );
        let history = catalog::History::open(&data);
        assert_eq!(history.batches[0].source, GenerationSource::Manual);
        assert_eq!(history.batches[0].paths.len(), 2);
        let previous = Arc::clone(worker.composition.as_ref().unwrap());
        fs::remove_file(second).unwrap();
        assert!(worker.run(Task::ReplayHistory { paths, seed: 9 }, &events));
        assert!(
            matches!(results.try_recv().unwrap(), Event::Finished(status) if status.contains("second.bmp"))
        );
        assert!(Arc::ptr_eq(&previous, worker.composition.as_ref().unwrap()));
        assert_eq!(catalog::History::open(&data).batches.len(), 1);
        drop(worker);
        fs::remove_dir_all(directory).unwrap();
    }
}
