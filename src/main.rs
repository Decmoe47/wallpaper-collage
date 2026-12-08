#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod catalog;
mod current_output;
mod layout;
mod platform;
mod render;
mod update;
mod version;
mod worker;

use current_output::OutputMode;
use render::{Format, Options, PreviewTile};
use slint::{
    CloseRequestResponse, ComponentHandle, Image, ModelRc, Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use unicode_segmentation::UnicodeSegmentation;
use worker::{Browse, Event, ExclusionFilter, Settings, Task};

slint::include_modules!();

type UpdateResult = Result<Option<update::Version>, String>;

const UPDATE_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const DATA_SUBDIRECTORY: &str = "WallpaperCollage";

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(windows)]
fn import_legacy_data(
    data: &std::path::Path,
    legacy_directories: impl IntoIterator<Item = PathBuf>,
) -> std::io::Result<()> {
    use std::{fs, io::ErrorKind};

    let settings_path = data.join("settings.json");
    match settings_path.symlink_metadata() {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for legacy in legacy_directories {
        let Ok(settings) = catalog::read_json::<Settings>(&legacy.join("settings.json")) else {
            continue;
        };
        catalog::write_json(&settings_path, &settings)?;
        let index = data.join(catalog::METADATA_FILENAME);
        if index
            .symlink_metadata()
            .is_err_and(|error| error.kind() == ErrorKind::NotFound)
        {
            // An unreadable or missing legacy index can be rebuilt by the next scan.
            let _ = fs::copy(legacy.join(catalog::METADATA_FILENAME), index);
        }
        break;
    }
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn imports_legacy_data_once_without_replacing_default_data() {
    use std::fs;

    let root = std::env::temp_dir().join(format!(
        "wallpaper-data-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let default = root.join("default");
    let legacy = root.join("legacy");
    let settings = Settings {
        close_to_tray: true,
        ..Settings::default()
    };
    let legacy_settings = legacy.join("settings.json");
    catalog::write_json(&legacy_settings, &settings).unwrap();
    let legacy_index = legacy.join(catalog::METADATA_FILENAME);
    fs::write(&legacy_index, "{}").unwrap();

    import_legacy_data(&default, [root.join("missing"), legacy.clone()]).unwrap();
    let settings_path = default.join("settings.json");
    let index_path = default.join(catalog::METADATA_FILENAME);
    let imported = catalog::read_json::<Settings>(&settings_path).unwrap();
    assert!(imported.close_to_tray);
    assert_eq!(
        fs::read(&legacy_index).unwrap(),
        fs::read(&index_path).unwrap()
    );

    catalog::write_json(
        &settings_path,
        &Settings {
            close_to_tray: false,
            ..imported
        },
    )
    .unwrap();
    fs::write(&legacy_index, "{ }").unwrap();
    import_legacy_data(&default, [legacy]).unwrap();
    assert!(
        !catalog::read_json::<Settings>(&settings_path)
            .unwrap()
            .close_to_tray
    );
    assert_eq!(fs::read_to_string(index_path).unwrap(), "{}");
    assert!(
        catalog::read_json::<Settings>(&legacy_settings)
            .unwrap()
            .close_to_tray
    );
    fs::remove_dir_all(root).unwrap();
}

fn main() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;
    let data = std::env::var_os("LOCALAPPDATA")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(DATA_SUBDIRECTORY);
    #[cfg(windows)]
    let (_instance, storage_warning) = match platform::instance_lock(&data) {
        Ok(file) => (
            Some(file),
            import_legacy_data(&data, platform::legacy_data_directories())
                .err()
                .map(|error| format!("无法导入旧设置 · {error}")),
        ),
        Err(error) if error.raw_os_error() == Some(32) => return Ok(()),
        Err(error) => (None, Some(format!("无法写入默认数据目录 · {error}"))),
    };
    let mut settings: Settings =
        catalog::read_json(&data.join("settings.json")).unwrap_or_default();
    settings.options = settings.options.sanitize();
    settings.schedule.minutes = settings.schedule.minutes.clamp(1, 1440);

    let ui = MainWindow::new()?;
    ui.set_app_version(version::DISPLAY.into());
    #[cfg(windows)]
    if let Some(warning) = storage_warning {
        ui.set_status(warning.into());
    }
    let starting_hidden = std::env::args_os().any(|arg| arg == "--tray");
    let (tasks, events, stop_reading) = worker::start(data, settings.clone());
    let (update_tasks, update_results) = channel();
    let controller = Rc::new(Controller {
        ui: ui.as_weak(),
        tray: WallpaperTray::new()?,
        tasks,
        events,
        stop_reading,
        update_tasks,
        update_results,
        update_checking: Cell::new(false),
        settings: RefCell::new(settings),
        photos: RefCell::new(Vec::new()),
        preview_tiles: RefCell::new(Vec::new()),
        hidden: Cell::new(starting_hidden),
        loaded: Cell::new(false),
        refresh_on_restore: Cell::new(false),
        browse_on_finish: Cell::new(false),
        scheduled_in_progress: Cell::new(false),
        output_pending: Cell::new(None),
        output_error: Cell::new(None),
        quit_pending: Cell::new(false),
        seed: Cell::new(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64,
        ),
        timer: slint::Timer::default(),
        schedule_timer: slint::Timer::default(),
        release_timer: slint::Timer::default(),
        update_timer: slint::Timer::default(),
        update_poll: slint::Timer::default(),
    });
    controller.show_sources();
    controller.show_options();
    controller.show_schedule();
    controller.show_current_output();
    ui.set_close_behavior(if controller.settings.borrow().close_to_tray {
        1
    } else {
        0
    });
    ui.set_startup_enabled(platform::startup_enabled());
    ui.set_recursive(controller.settings.borrow().recursive);
    ui.set_format_index(match controller.settings.borrow().format {
        Format::Png => 0,
        Format::Jpeg => 1,
        Format::WebP => 2,
    });

    macro_rules! on {
        ($callback:ident, |$control:ident $(, $arg:ident)*| $action:expr) => {{
            let $control = Rc::clone(&controller);
            ui.$callback(move |$($arg),*| $action);
        }};
    }
    on!(on_add_folder, |app| app.choose_sources(true));
    on!(on_add_files, |app| app.choose_sources(false));
    on!(on_remove_source, |app, index| app.remove_source(index));
    on!(on_toggle_source, |app, index| app.toggle_source(index));
    on!(on_open_source, |app, index| {
        if let Some(path) = app.settings.borrow().sources.get(index as usize) {
            app.reveal_path(path);
        }
    });
    on!(on_copy_source_path, |app, path| {
        match platform::copy_path(path.as_str()) {
            Ok(()) => true,
            Err(error) => {
                app.ui().set_status(error.to_string().into());
                false
            }
        }
    });
    on!(on_fit_source_path, |app, path, width| {
        let ui = app.ui();
        fit_source_path(path.as_str(), width, |text| {
            ui.invoke_measure_source_path(text.into())
        })
        .into()
    });
    on!(on_refresh, |app| app.scan());
    on!(on_cancel_read, |app| app.cancel_read());
    on!(on_recursion_changed, |app| {
        app.settings.borrow_mut().recursive = app.ui().get_recursive();
        app.scan();
    });
    on!(on_change_page, |app, page| {
        app.browse(page);
    });
    on!(on_open_page, |app, page| app.open_page(page));
    on!(on_toggle_photo, |app, index| app.toggle_photo(index));
    on!(on_reveal_library_photo, |app, index| {
        if let Some(photo) = app.photos.borrow().get(index as usize) {
            app.reveal_path(&photo.path);
        }
    });
    on!(on_regenerate, |app| {
        app.next_seed();
        app.generate();
    });
    on!(on_change_minimum_count, |app, count| app
        .change_options(|opts| opts.minimum_count = count as usize));
    on!(on_change_maximum_count, |app, count| app
        .change_options(|opts| opts.maximum_count = count as usize));
    on!(on_change_gap, |app, gap| app
        .change_options(|opts| opts.gap = gap as u32));
    on!(on_change_emphasis, |app, emphasis| app
        .change_options(|opts| opts.emphasis = emphasis as u32));
    on!(on_change_background, |app, color| app
        .change_options(|opts| opts.background = color as usize));
    on!(on_change_crop, |app, crop| app
        .change_options(|opts| opts.crop = crop));
    on!(on_change_size, |app| app.change_size());
    on!(on_use_monitor_size, |app| app.use_monitor());
    on!(on_format_changed, |app| app.change_format());
    on!(on_save_wallpaper, |app| app.save());
    on!(on_set_wallpaper, |app| app
        .dispatch(Task::Apply, "正在设置桌面壁纸…"));
    on!(on_reveal_preview_photo, |app, index| app
        .reveal_photo(index));
    on!(on_toggle_preview_photo, |app, index| app
        .toggle_preview(index));
    on!(on_close_behavior_changed, |app| {
        app.settings.borrow_mut().close_to_tray = app.ui().get_close_behavior() == 1;
        app.store("正在保存关闭行为…");
    });
    on!(on_schedule_enabled_changed, |app| {
        app.settings.borrow_mut().schedule.enabled = app.ui().get_schedule_enabled();
        app.commit_schedule();
    });
    on!(on_schedule_apply_changed, |app| {
        app.settings.borrow_mut().schedule.apply = app.ui().get_schedule_apply();
        app.commit_schedule();
    });
    on!(on_schedule_interval_changed, |app| app
        .update_schedule_interval());
    on!(on_pick_schedule_directory, |app| app
        .pick_schedule_directory());
    on!(on_clear_schedule_directory, |app| {
        app.settings.borrow_mut().schedule.directory = None;
        app.commit_schedule();
    });
    on!(on_run_schedule_now, |app| app.run_scheduled());
    on!(on_pick_current_output_directory, |app| app
        .pick_current_output_directory());
    on!(on_clear_current_output_directory, |app| {
        app.settings.borrow_mut().current_output.directory = None;
        app.commit_current_output();
    });
    on!(on_include_source_output_changed, |app| {
        app.settings.borrow_mut().current_output.include_sources =
            app.ui().get_include_source_output();
        app.commit_current_output();
    });
    on!(on_current_output_mode_changed, |app| {
        app.settings.borrow_mut().current_output.mode =
            match app.ui().get_current_output_mode_index() {
                0 => OutputMode::Copy,
                _ => OutputMode::HardLink,
            };
        app.commit_current_output();
    });
    on!(on_startup_changed, |app| app.update_startup());
    on!(on_check_update, |app| app.start_update_check(true));
    on!(on_open_release_page, |app| app.open_release_page());
    on!(on_open_repository, |app| app.open_repository());

    let weak = Rc::downgrade(&controller);
    controller.tray.on_open_window(move || {
        if let Some(controller) = weak.upgrade() {
            controller.restore_window();
        }
    });
    let weak = Rc::downgrade(&controller);
    controller.tray.on_quit_app(move || {
        if let Some(controller) = weak.upgrade() {
            controller.request_quit();
        }
    });
    let weak = Rc::downgrade(&controller);
    ui.window().on_close_requested(move || {
        if let Some(controller) = weak.upgrade() {
            if controller.settings.borrow().close_to_tray {
                controller.hide_window();
            } else {
                controller.request_quit();
            }
        }
        CloseRequestResponse::KeepWindowShown
    });
    controller.arm_schedule();
    controller.arm_updates();
    if starting_hidden {
        controller.tray.show()?;
    } else {
        ui.show()?;
    }
    let scan_on_startup = {
        let settings = controller.settings.borrow();
        settings.current_output.directory.is_some()
            || (!starting_hidden && !settings.sources.is_empty())
    };
    if scan_on_startup {
        controller.scan();
    }
    slint::run_event_loop_until_quit()
}

struct LibraryPhoto {
    path: PathBuf,
    excluded_by_folder: bool,
}

struct Controller {
    ui: slint::Weak<MainWindow>,
    tray: WallpaperTray,
    tasks: Sender<Task>,
    events: Receiver<Event>,
    stop_reading: Arc<AtomicBool>,
    update_tasks: Sender<UpdateResult>,
    update_results: Receiver<UpdateResult>,
    update_checking: Cell<bool>,
    settings: RefCell<Settings>,
    photos: RefCell<Vec<LibraryPhoto>>,
    preview_tiles: RefCell<Vec<PreviewTile>>,
    hidden: Cell<bool>,
    loaded: Cell<bool>,
    refresh_on_restore: Cell<bool>,
    browse_on_finish: Cell<bool>,
    scheduled_in_progress: Cell<bool>,
    output_pending: Cell<Option<u64>>,
    output_error: Cell<Option<String>>,
    quit_pending: Cell<bool>,
    seed: Cell<u64>,
    timer: slint::Timer,
    schedule_timer: slint::Timer,
    release_timer: slint::Timer,
    update_timer: slint::Timer,
    update_poll: slint::Timer,
}

fn fit_source_path(path: &str, available: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(path) <= available {
        return path.to_string();
    }

    let boundaries: Vec<_> = path
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .chain([path.len()])
        .collect();
    let separators: Vec<_> = path
        .match_indices(['\\', '/'])
        .map(|(index, _)| index)
        .collect();
    let render = |head: usize, tail: usize| format!("{}…{}", &path[..head], &path[tail..]);

    // Keep whole leading and trailing components, trying every pairing instead
    // of returning the first one that happens to fit.
    let mut best: Option<(usize, usize)> = None;
    for &separator in &separators {
        let mut head = separator + 1;
        let start = separators.partition_point(|&tail| tail <= head);
        let tails = &separators[start..];
        let Some((&last, rest)) = tails.split_last() else {
            break;
        };
        if measure(&render(head, last)) > available {
            continue;
        }
        let (mut low, mut high) = (0, rest.len());
        while low < high {
            let middle = (low + high) / 2;
            if measure(&render(head, rest[middle])) <= available {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        let mut tail = rest.get(low).copied().unwrap_or(last);

        let first = boundaries.partition_point(|&boundary| boundary <= head);
        let last = boundaries.partition_point(|&boundary| boundary < tail);
        let (mut low, mut high) = (first, last);
        while low < high {
            let middle = (low + high) / 2;
            if measure(&render(boundaries[middle], tail)) <= available {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        if low > first {
            head = boundaries[low - 1];
        }

        let first = boundaries.partition_point(|&boundary| boundary <= head);
        let (mut low, mut high) = (first, last);
        while low < high {
            let middle = (low + high) / 2;
            if measure(&render(head, boundaries[middle])) <= available {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        tail = boundaries[low.min(last)];

        if best.is_none_or(|(kept_head, kept_tail)| {
            path[..kept_head].chars().count() + path[kept_tail..].chars().count()
                < path[..head].chars().count() + path[tail..].chars().count()
        }) {
            best = Some((head, tail));
        }
    }

    let Some((head, tail)) = best else {
        // A single component is wider than the row. Keep more of the
        // destination than the prefix, cutting only between graphemes.
        let count = boundaries.len() - 1;
        let mut best = String::from("…");
        let mut low = 1;
        let mut high = count.saturating_sub(1);
        while low <= high {
            let kept = (low + high) / 2;
            let head = kept.div_ceil(3);
            let tail = kept - head;
            let shortened = render(boundaries[head], boundaries[count - tail]);
            if measure(&shortened) <= available {
                best = shortened;
                low = kept + 1;
            } else {
                high = kept - 1;
            }
        }
        return best;
    };

    render(head, tail)
}

impl Controller {
    fn ui(&self) -> MainWindow {
        self.ui
            .upgrade()
            .expect("window is active while handling its callbacks")
    }

    fn show_sources(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        let mut names = Vec::with_capacity(settings.sources.len());
        let mut details = Vec::with_capacity(settings.sources.len());
        for source in &settings.sources {
            let disabled = settings.disabled_folders.contains(source);
            let name = source
                .file_name()
                .unwrap_or(source.as_os_str())
                .to_string_lossy();
            names.push(if disabled {
                format!("{name}（已禁用）").into()
            } else {
                name.as_ref().into()
            });
            let absolute = std::path::absolute(source).ok();
            details.push(SourceInfo {
                path: absolute
                    .as_deref()
                    .unwrap_or(source)
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                folder: disabled || source.is_dir(),
                disabled,
            });
        }
        let index = ui
            .get_source_index()
            .clamp(0, names.len().saturating_sub(1) as i32);
        ui.set_sources(ModelRc::from(names.as_slice()));
        ui.set_source_details(ModelRc::from(details.as_slice()));
        ui.set_source_index(index);
    }

    fn show_options(&self) {
        let ui = self.ui();
        let options = self.settings.borrow().options;
        ui.set_minimum_count(options.minimum_count as i32);
        ui.set_maximum_count(options.maximum_count as i32);
        ui.set_gap(options.gap as i32);
        ui.set_emphasis(options.emphasis as i32);
        ui.set_background_index(options.background as i32);
        ui.set_crop(options.crop);
        ui.set_output_width(options.width.to_string().into());
        ui.set_output_height(options.height.to_string().into());
        ui.set_resolution(format!("{} × {}", options.width, options.height).into());
    }

    fn dispatch(self: &Rc<Self>, task: Task, status: &str) {
        let ui = self.ui();
        if ui.get_busy() {
            return;
        }
        let reading = task.can_stop_reading();
        self.stop_reading.store(false, Ordering::Relaxed);
        if self.tasks.send(task).is_err() {
            ui.set_status("图片处理线程已经停止".into());
            return;
        }
        ui.set_busy(true);
        ui.set_reading(reading);
        ui.set_status(status.into());
        let controller = Rc::downgrade(self);
        self.timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(30),
            move || {
                if let Some(controller) = controller.upgrade() {
                    controller.receive();
                }
            },
        );
    }

    fn cancel_read(&self) {
        let ui = self.ui();
        if ui.get_reading() && !self.stop_reading.swap(true, Ordering::Relaxed) {
            ui.set_cancel_pending(true);
            ui.set_status("正在停止读取…".into());
        }
    }

    fn receive(self: &Rc<Self>) {
        let ui = self.ui();
        loop {
            match self.events.try_recv() {
                Ok(Event::Progress(status)) => {
                    if !ui.get_cancel_pending() {
                        ui.set_status(status.into());
                    }
                }
                Ok(Event::ScanCancelled {
                    sources,
                    disabled_folders,
                    recursive,
                }) => {
                    {
                        let mut settings = self.settings.borrow_mut();
                        settings.sources = sources;
                        settings.disabled_folders = disabled_folders;
                        settings.recursive = recursive;
                    }
                    ui.set_recursive(recursive);
                    self.show_sources();
                    if self.scheduled_in_progress.replace(false) {
                        self.show_schedule_result(worker::READ_CANCELLED);
                    }
                    ui.set_status(worker::READ_CANCELLED.into());
                    ui.set_busy(false);
                }
                Ok(Event::Library {
                    photos,
                    page,
                    pages,
                    total,
                    matched,
                    ready,
                    skipped,
                }) => {
                    self.photos.replace(
                        photos
                            .iter()
                            .map(|photo| LibraryPhoto {
                                path: photo.path.clone(),
                                excluded_by_folder: photo.excluded_by_folder,
                            })
                            .collect(),
                    );
                    let mut entries = Vec::new();
                    let displayed = photos.len();
                    for (index, photo) in photos.into_iter().enumerate() {
                        if self.hidden.get() || ui.get_screen_page() != 1 {
                            break;
                        }
                        let thumbnail = photo
                            .pixels
                            .map(|pixels| {
                                let (width, height) = pixels.dimensions();
                                Image::from_rgba8(
                                    SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
                                        pixels.as_raw(),
                                        width,
                                        height,
                                    ),
                                )
                            })
                            .unwrap_or_default();
                        entries.push(LibraryImage {
                            name: photo.name.into(),
                            thumbnail,
                            excluded: photo.excluded,
                            excluded_by_folder: photo.excluded_by_folder,
                            row: (index / 6) as i32,
                            column: (index % 6) as i32,
                        });
                    }
                    ui.set_photos(ModelRc::from(entries.as_slice()));
                    ui.set_library_rows(entries.len().div_ceil(6) as i32);
                    ui.set_page(page as i32);
                    ui.set_pages(pages as i32);
                    ui.set_library_range(if matched > 0 {
                        let start = page * catalog::PAGE_SIZE;
                        format!(
                            "显示第 {}–{} 张 · 匹配 {matched} 张",
                            start + 1,
                            start + displayed
                        )
                        .into()
                    } else {
                        "匹配 0 张".into()
                    });
                    ui.set_has_assets(ready > 0);
                    let summary = if skipped > 0 || ready != total {
                        format!("{ready} / {total} 张可用")
                    } else {
                        format!("共 {total} 张")
                    };
                    ui.set_library_summary(summary.into());
                }
                Ok(Event::Preview {
                    image,
                    tiles,
                    count,
                    portraits,
                    status,
                }) => {
                    if self.scheduled_in_progress.replace(false) || self.hidden.get() {
                        self.show_schedule_result(&status);
                    }
                    if self.hidden.get() {
                        self.refresh_on_restore.set(true);
                    } else {
                        ui.set_has_preview(image.is_some());
                        let options = self.settings.borrow().options;
                        ui.set_preview_aspect(options.width as f32 / options.height as f32);
                        let preview = image
                            .map(|pixels| {
                                let (width, height) = pixels.dimensions();
                                Image::from_rgb8(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                                    pixels.as_raw(),
                                    width,
                                    height,
                                ))
                            })
                            .unwrap_or_default();
                        ui.set_preview(preview);
                        ui.set_preview_summary(if count > 0 {
                            format!("{count} 张 · {portraits} 张竖图").into()
                        } else {
                            "".into()
                        });
                        self.preview_tiles.replace(tiles);
                        self.show_preview_menu();
                    }
                    ui.set_status(status.into());
                    ui.set_busy(false);
                }
                Ok(Event::Scheduled(status)) => {
                    self.scheduled_in_progress.set(false);
                    self.loaded.set(true);
                    self.refresh_on_restore.set(true);
                    self.show_schedule_result(&status);
                    ui.set_status(status.into());
                    ui.set_busy(false);
                }
                Ok(Event::Finished(status)) => {
                    ui.set_status(status.into());
                    ui.set_busy(false);
                }
                Ok(Event::OutputPending(id)) => {
                    self.output_pending.set(Some(id));
                    self.output_error.set(None);
                }
                Ok(Event::OutputFinished { id, error }) => {
                    if self.output_pending.get() == Some(id) {
                        self.output_pending.set(None);
                        self.output_error.set(error);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    ui.set_status("图片处理线程已经停止".into());
                    ui.set_busy(false);
                    self.output_pending.set(None);
                    break;
                }
            }
        }
        if !ui.get_busy() {
            let output_pending = self.output_pending.get().is_some();
            if !output_pending {
                self.timer.stop();
            }
            ui.set_reading(false);
            ui.set_cancel_pending(false);
            if let Some(error) = self.output_error.take() {
                ui.set_status(format!("{} · {error}", ui.get_status()).into());
                if self.hidden.get() {
                    self.show_schedule_result(&error);
                }
            }
            let cancelled = self.stop_reading.load(Ordering::Relaxed);
            let browse = self.browse_on_finish.replace(false);
            if self.quit_pending.get() {
                if !output_pending {
                    let _ = slint::quit_event_loop();
                }
            } else if !self.hidden.get() && !cancelled {
                if self.refresh_on_restore.replace(false) {
                    self.restore_preview();
                } else if browse {
                    self.browse(ui.get_page());
                }
            }
        }
    }

    fn browse_request(&self, page: i32) -> Option<Browse> {
        let ui = self.ui();
        (ui.get_screen_page() == 1 && !self.hidden.get()).then(|| Browse {
            page: page.max(0) as usize,
            query: ui.get_library_query().to_string(),
            exclusion: match ui.get_library_exclusion_filter() {
                1 => ExclusionFilter::Excluded,
                2 => ExclusionFilter::Included,
                _ => ExclusionFilter::All,
            },
        })
    }

    fn browse(self: &Rc<Self>, page: i32) {
        if let Some(browse) = self.browse_request(page) {
            self.dispatch(Task::Browse(browse), "正在读取图片库…");
        }
    }

    fn open_page(self: &Rc<Self>, page: i32) {
        let ui = self.ui();
        if ui.get_screen_page() == page {
            return;
        }
        ui.set_screen_page(page);
        if page == 1 {
            if ui.get_busy() {
                self.browse_on_finish.set(true);
            } else {
                self.browse(ui.get_page());
            }
        } else {
            self.photos.borrow_mut().clear();
            ui.set_photos(ModelRc::default());
        }
    }

    fn show_preview_menu(&self) {
        let settings = self.settings.borrow();
        let images: Vec<_> = self
            .preview_tiles
            .borrow()
            .iter()
            .map(|tile| PreviewImage {
                name: tile
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                excluded: settings.excluded.contains(&tile.path),
                left: tile.bounds[0],
                top: tile.bounds[1],
                wide: tile.bounds[2],
                tall: tile.bounds[3],
            })
            .collect();
        self.ui()
            .set_preview_images(ModelRc::from(images.as_slice()));
    }

    fn change_exclusion(&self, path: PathBuf) -> bool {
        let mut settings = self.settings.borrow_mut();
        if settings.excluded.remove(&path) {
            false
        } else {
            settings.excluded.insert(path);
            true
        }
    }

    fn toggle_preview(self: &Rc<Self>, index: i32) {
        if self.ui().get_busy() {
            return;
        }
        let Some(path) = self
            .preview_tiles
            .borrow()
            .get(index as usize)
            .map(|tile| tile.path.clone())
        else {
            return;
        };
        let excluded = self.change_exclusion(path);
        self.show_preview_menu();
        self.store(if excluded {
            "保存排除项…"
        } else {
            "保存恢复项…"
        });
    }

    fn reveal_photo(&self, index: i32) {
        if let Some(tile) = self.preview_tiles.borrow().get(index as usize) {
            self.reveal_path(&tile.path);
        }
    }

    fn reveal_path(&self, path: &std::path::Path) {
        let path = path.to_owned();
        let ui = self.ui.clone();
        // Explorer and filesystem calls can block while the window must stay responsive.
        if let Err(error) = std::thread::Builder::new()
            .name("explorer-reveal".into())
            .spawn(move || {
                if let Err(error) = platform::reveal(&path) {
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        ui.set_status(error.to_string().into());
                    });
                }
            })
        {
            self.ui()
                .set_status(format!("无法启动资源管理器操作：{error}").into());
        }
    }

    fn next_seed(&self) -> u64 {
        let seed = self.seed.get().wrapping_add(1);
        self.seed.set(seed);
        seed
    }

    fn store(self: &Rc<Self>, status: &str) {
        self.dispatch(Task::Store(self.settings.borrow().clone()), status);
    }

    fn show_schedule(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        let schedule = &settings.schedule;
        ui.set_schedule_enabled(schedule.enabled);
        ui.set_schedule_apply(schedule.apply);
        ui.set_schedule_minutes(schedule.minutes.to_string().into());
        ui.set_schedule_directory(
            schedule
                .directory
                .as_deref()
                .map(|dir| dir.to_string_lossy().as_ref().into())
                .unwrap_or_default(),
        );
    }

    fn show_schedule_result(&self, status: &str) {
        self.tray.set_status(format!("壁纸拼贴 · {status}").into());
    }

    fn show_current_output(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        let output = &settings.current_output;
        ui.set_include_source_output(output.include_sources);
        ui.set_current_output_mode_index(match output.mode {
            OutputMode::Copy => 0,
            OutputMode::HardLink => 1,
        });
        ui.set_current_output_directory(
            output
                .directory
                .as_deref()
                .map(|dir| dir.to_string_lossy().as_ref().into())
                .unwrap_or_default(),
        );
    }

    fn commit_current_output(self: &Rc<Self>) {
        self.show_current_output();
        self.store("正在更新当前壁纸输出…");
    }

    fn update_schedule_interval(self: &Rc<Self>) {
        let ui = self.ui();
        let Ok(minutes @ 1..=1440) = ui.get_schedule_minutes().trim().parse::<u32>() else {
            return;
        };
        self.settings.borrow_mut().schedule.minutes = minutes;
        self.commit_schedule();
    }

    fn commit_schedule(self: &Rc<Self>) {
        self.show_schedule();
        self.arm_schedule();
        self.store("正在保存定时设置…");
    }

    fn arm_schedule(self: &Rc<Self>) {
        self.schedule_timer.stop();
        let schedule = &self.settings.borrow().schedule;
        if schedule.runnable() && !self.quit_pending.get() {
            self.schedule_after(Duration::from_secs(u64::from(schedule.minutes) * 60));
        }
    }

    fn schedule_after(self: &Rc<Self>, duration: Duration) {
        let weak = Rc::downgrade(self);
        self.schedule_timer
            .start(slint::TimerMode::SingleShot, duration, move || {
                if let Some(controller) = weak.upgrade() {
                    if controller.ui().get_busy() {
                        controller.schedule_after(Duration::from_secs(2));
                    } else {
                        controller.run_scheduled();
                    }
                }
            });
    }

    fn run_scheduled(self: &Rc<Self>) {
        if self.quit_pending.get() || self.ui().get_busy() {
            return;
        }
        let settings = self.settings.borrow().clone();
        if !settings.schedule.enabled {
            return;
        }
        if settings.sources.is_empty() || !settings.schedule.ready() {
            self.show_schedule_result("请选择图片来源及输出方式");
            self.ui().set_status("请选择图片来源及输出方式".into());
        } else {
            self.scheduled_in_progress.set(true);
            self.loaded.set(true);
            self.dispatch(
                Task::Scheduled {
                    settings,
                    seed: self.next_seed(),
                    preview: !self.hidden.get(),
                    browse: self.browse_request(self.ui().get_page()),
                },
                "正在定时生成壁纸…",
            );
        }
        self.arm_schedule();
    }

    fn arm_updates(self: &Rc<Self>) {
        if self.update_due() {
            self.start_update_check(false);
        }
        let weak = Rc::downgrade(self);
        self.update_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(3600),
            move || {
                if let Some(controller) = weak.upgrade()
                    && controller.update_due()
                {
                    controller.start_update_check(false);
                }
            },
        );
    }

    fn update_due(&self) -> bool {
        self.settings
            .borrow()
            .last_update_check
            .is_none_or(|last| now_seconds().saturating_sub(last) >= UPDATE_INTERVAL.as_secs())
    }

    fn start_update_check(self: &Rc<Self>, manual: bool) {
        if self.update_checking.replace(true) {
            return;
        }
        let ui = self.ui();
        ui.set_update_checking(true);
        if manual {
            ui.set_update_status("正在检查更新…".into());
        }
        let sender = self.update_tasks.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let _ = sender.send(update::check());
            });
        if spawned.is_err() {
            self.finish_update(Err("无法启动检查更新的线程".into()), manual);
            return;
        }
        let weak = Rc::downgrade(self);
        self.update_poll.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(200),
            move || {
                if let Some(controller) = weak.upgrade() {
                    controller.poll_update(manual);
                }
            },
        );
    }

    fn poll_update(self: &Rc<Self>, manual: bool) {
        let result = match self.update_results.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("检查更新意外中断".into()),
        };
        self.update_poll.stop();
        self.finish_update(result, manual);
    }

    fn finish_update(self: &Rc<Self>, result: UpdateResult, manual: bool) {
        self.update_checking.set(false);
        let ui = self.ui();
        ui.set_update_checking(false);
        let latest = match result {
            Ok(latest) => latest,
            Err(error) => {
                ui.set_update_status(error.clone().into());
                if manual {
                    ui.set_status(error.into());
                }
                return;
            }
        };
        let checked_at = now_seconds();
        self.settings.borrow_mut().last_update_check = Some(checked_at);
        let _ = self.tasks.send(Task::UpdateChecked(checked_at));
        let current = update::Version::current();
        match latest.filter(|version| *version > current) {
            Some(version) => {
                ui.set_update_available(true);
                ui.set_update_version(format!("v{version}").into());
                ui.set_update_status(format!("发现新版本 v{version}").into());
                if manual {
                    ui.set_status(format!("发现新版本 v{version}，已打开下载页面").into());
                    self.open_release_page();
                }
            }
            None => {
                ui.set_update_available(false);
                ui.set_update_version("".into());
                ui.set_update_status("已是最新版本".into());
                if manual {
                    ui.set_status("已是最新版本".into());
                }
            }
        }
    }

    fn open_release_page(&self) {
        if let Err(error) = platform::open_url(update::DOWNLOAD_URL) {
            self.ui().set_status(error.to_string().into());
        }
    }

    fn open_repository(&self) {
        if let Err(error) = platform::open_url(update::REPOSITORY_URL) {
            self.ui().set_status(error.to_string().into());
        }
    }

    fn update_startup(&self) {
        let ui = self.ui();
        match platform::set_startup(ui.get_startup_enabled()) {
            Ok(()) => ui.set_status("开机启动设置已保存".into()),
            Err(error) => {
                ui.set_startup_enabled(platform::startup_enabled());
                ui.set_status(format!("无法更新开机启动 · {error}").into());
            }
        }
    }

    fn hide_window(self: &Rc<Self>) {
        if self.hidden.get() {
            return;
        }
        if let Err(error) = self.tray.show() {
            self.ui().set_status(error.to_string().into());
            return;
        }
        if self.ui().hide().is_err() {
            let _ = self.tray.hide();
            return;
        }
        self.hidden.set(true);
        let weak = Rc::downgrade(self);
        self.release_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(120),
            move || {
                if let Some(controller) = weak.upgrade()
                    && controller.hidden.get()
                {
                    let ui = controller.ui();
                    ui.set_has_preview(false);
                    ui.set_preview(Image::default());
                    ui.set_photos(ModelRc::default());
                    ui.set_preview_images(ModelRc::default());
                    controller.photos.borrow_mut().clear();
                    controller.preview_tiles.borrow_mut().clear();
                    controller.refresh_on_restore.set(true);
                    let _ = controller.tasks.send(Task::Release);
                }
            },
        );
    }

    fn restore_window(self: &Rc<Self>) {
        let ui = self.ui();
        if ui.show().is_err() {
            return;
        }
        ui.window().set_minimized(false);
        self.hidden.set(false);
        self.release_timer.stop();
        let _ = self.tray.hide();
        if !self.loaded.get() || self.refresh_on_restore.get() {
            ui.set_screen_page(0);
            if ui.get_busy() {
                self.refresh_on_restore.set(true);
            } else {
                self.refresh_on_restore.set(false);
                self.restore_preview();
            }
        }
    }

    fn restore_preview(self: &Rc<Self>) {
        if self.loaded.get() {
            self.dispatch(Task::Redraw, "正在恢复预览…");
        } else if !self.settings.borrow().sources.is_empty() {
            self.scan();
        }
    }

    fn request_quit(&self) {
        self.quit_pending.set(true);
        self.schedule_timer.stop();
        let ui = self.ui();
        if ui.get_reading() {
            self.stop_reading.store(true, Ordering::Relaxed);
        }
        if self.output_pending.get().is_none() && (!ui.get_busy() || ui.get_reading()) {
            let _ = slint::quit_event_loop();
        }
    }

    fn scan(self: &Rc<Self>) {
        self.loaded.set(true);
        self.dispatch(
            Task::Scan {
                settings: self.settings.borrow().clone(),
                seed: self.seed.get(),
                browse: self.browse_request(0),
            },
            "正在读取图片来源…",
        );
    }

    fn generate(self: &Rc<Self>) {
        self.dispatch(
            Task::Generate {
                settings: self.settings.borrow().clone(),
                seed: self.seed.get(),
                browse: self.browse_request(self.ui().get_page()),
            },
            "正在生成预览…",
        );
    }

    fn remove_source(self: &Rc<Self>, index: i32) {
        let mut settings = self.settings.borrow_mut();
        if index < 0 || index as usize >= settings.sources.len() {
            return;
        }
        let source = settings.sources.remove(index as usize);
        settings.disabled_folders.remove(&source);
        drop(settings);
        self.show_sources();
        self.scan();
    }

    fn toggle_source(self: &Rc<Self>, index: i32) {
        if self.ui().get_busy() {
            return;
        }
        let mut settings = self.settings.borrow_mut();
        let Some(source) = settings.sources.get(index as usize).cloned() else {
            return;
        };
        if !settings.disabled_folders.remove(&source) {
            if !source.is_dir() {
                return;
            }
            settings.disabled_folders.insert(source);
        }
        drop(settings);
        self.show_sources();
        self.generate();
    }

    fn toggle_photo(self: &Rc<Self>, index: i32) {
        let photos = self.photos.borrow();
        let Some(photo) = photos
            .get(index as usize)
            .filter(|photo| !photo.excluded_by_folder)
        else {
            return;
        };
        self.change_exclusion(photo.path.clone());
        drop(photos);
        self.generate();
    }

    fn change_options(self: &Rc<Self>, change: impl FnOnce(&mut Options)) {
        let mut settings = self.settings.borrow_mut();
        change(&mut settings.options);
        settings.options = settings.options.sanitize();
        drop(settings);
        self.show_options();
        self.generate();
    }

    fn change_size(self: &Rc<Self>) {
        let ui = self.ui();
        match (
            ui.get_output_width().trim().parse(),
            ui.get_output_height().trim().parse(),
        ) {
            (Ok(width), Ok(height)) if render::valid_size(width, height) => {
                self.change_options(|opts| {
                    opts.width = width;
                    opts.height = height;
                });
            }
            _ => ui.set_status("请输入 320–8192 × 240–8192，且不超过 4000 万像素".into()),
        }
    }

    fn use_monitor(self: &Rc<Self>) {
        match platform::primary_resolution() {
            Some((width, height)) if render::valid_size(width, height) => {
                self.change_options(|opts| {
                    opts.width = width;
                    opts.height = height;
                });
            }
            _ => self
                .ui()
                .set_status("无法应用主屏分辨率，请手动输入".into()),
        }
    }

    fn change_format(self: &Rc<Self>) {
        let mut settings = self.settings.borrow_mut();
        settings.format = match self.ui().get_format_index() {
            1 => Format::Jpeg,
            2 => Format::WebP,
            _ => Format::Png,
        };
        let settings = settings.clone();
        self.dispatch(Task::Store(settings), "正在保存设置…");
    }

    #[cfg(windows)]
    fn pick_schedule_directory(self: &Rc<Self>) {
        let ui = self.ui();
        let directory = rfd::FileDialog::new()
            .set_parent(&ui.window().window_handle())
            .set_title("选择壁纸自动保存文件夹")
            .pick_folder();
        if let Some(directory) = directory {
            self.settings.borrow_mut().schedule.directory = Some(directory);
            self.commit_schedule();
        }
    }

    #[cfg(not(windows))]
    fn pick_schedule_directory(self: &Rc<Self>) {
        self.ui()
            .set_status("文件夹选择器仅在 Windows 上可用".into());
    }

    #[cfg(windows)]
    fn pick_current_output_directory(self: &Rc<Self>) {
        let ui = self.ui();
        let directory = rfd::FileDialog::new()
            .set_parent(&ui.window().window_handle())
            .set_title("选择当前壁纸输出文件夹")
            .pick_folder();
        if let Some(directory) = directory {
            self.settings.borrow_mut().current_output.directory = Some(directory);
            self.commit_current_output();
        }
    }

    #[cfg(not(windows))]
    fn pick_current_output_directory(self: &Rc<Self>) {
        self.ui()
            .set_status("文件夹选择器仅在 Windows 上可用".into());
    }

    #[cfg(windows)]
    fn choose_sources(self: &Rc<Self>, folder: bool) {
        let ui = self.ui();
        let dialog = rfd::FileDialog::new().set_parent(&ui.window().window_handle());
        let paths = if folder {
            dialog
                .set_title("选择图片文件夹")
                .pick_folder()
                .into_iter()
                .collect()
        } else {
            dialog
                .set_title("选择图片")
                .add_filter("图片", &["jpg", "jpeg", "png", "webp", "bmp"])
                .pick_files()
                .unwrap_or_default()
        };
        let mut settings = self.settings.borrow_mut();
        let before = settings.sources.len();
        for path in paths {
            if !settings.sources.contains(&path) {
                settings.sources.push(path);
            }
        }
        if settings.sources.len() != before {
            let last = settings.sources.len() as i32 - 1;
            drop(settings);
            self.show_sources();
            ui.set_source_index(last);
            self.scan();
        }
    }

    #[cfg(windows)]
    fn save(self: &Rc<Self>) {
        let ui = self.ui();
        let format = self.settings.borrow().format;
        let extension = format.extension();
        let extensions: &[&str] = if matches!(format, Format::Jpeg) {
            &["jpg", "jpeg"]
        } else {
            &[extension]
        };
        let Some(path) = rfd::FileDialog::new()
            .set_parent(&ui.window().window_handle())
            .set_title("导出拼贴壁纸")
            .set_file_name(format!("壁纸拼贴.{extension}"))
            .add_filter(format.name(), extensions)
            .save_file()
        else {
            return;
        };
        if !path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                extensions
                    .iter()
                    .any(|candidate| ext.eq_ignore_ascii_case(candidate))
            })
        {
            ui.set_status(format!("文件名应以 .{extension} 结尾").into());
            return;
        }
        self.dispatch(Task::Export(path, format), "正在合成并导出壁纸…");
    }

    #[cfg(not(windows))]
    fn choose_sources(self: &Rc<Self>, _folder: bool) {
        self.ui().set_status("图片选择器仅在 Windows 上可用".into());
    }

    #[cfg(not(windows))]
    fn save(self: &Rc<Self>) {
        self.ui().set_status("导出对话框仅在 Windows 上可用".into());
    }
}

#[cfg(test)]
mod tests {
    use super::fit_source_path;
    use unicode_segmentation::UnicodeSegmentation;

    fn width(text: &str) -> f32 {
        text.graphemes(true)
            .map(|grapheme| {
                if grapheme.chars().all(|character| character.is_ascii()) {
                    6.0
                } else {
                    12.0
                }
            })
            .sum()
    }

    fn assert_elision_of(path: &str, fitted: &str, available: f32) {
        assert!(
            width(fitted) <= available,
            "{fitted:?} is wider than {available}"
        );
        let Some(index) = fitted.find('…') else {
            assert_eq!(fitted, path);
            return;
        };
        let head = &fitted[..index];
        let tail = &fitted[index + '…'.len_utf8()..];
        assert!(path.starts_with(head), "{fitted:?} keeps a leading slice");
        assert!(path.ends_with(tail), "{fitted:?} keeps a trailing slice");
        assert!(
            head.len() + tail.len() < path.len(),
            "{fitted:?} elides nothing"
        );
        let boundaries: Vec<_> = path
            .grapheme_indices(true)
            .map(|(index, _)| index)
            .chain([path.len()])
            .collect();
        assert!(boundaries.binary_search(&head.len()).is_ok());
        assert!(boundaries.binary_search(&(path.len() - tail.len())).is_ok());
    }

    const LONG: &str = r"C:\Users\Alice\Pictures\三次元\表\2026年\1~7月";

    #[test]
    fn keeps_whole_path_when_it_fits() {
        let fitted = fit_source_path(LONG, width(LONG), width);
        assert_eq!(fitted, LONG);
    }

    #[test]
    fn uses_the_space_left_by_whole_components() {
        let expected = r"C:\Users\Alice\Pictures\…\2026年\1~7月";
        let fitted = fit_source_path(LONG, width(expected), width);
        assert_eq!(fitted, expected);
    }

    #[test]
    fn keeps_leading_and_trailing_components_when_narrow() {
        let expected = r"C:\…\1~7月";
        let fitted = fit_source_path(LONG, width(expected), width);
        assert_eq!(fitted, expected);
    }

    #[test]
    fn shortens_a_long_component_from_its_middle() {
        let path = r"C:\Users\Alice\Pictures\WallpapersAndScreenshotsBackup\2026年\1~7月";
        let fitted = fit_source_path(path, 250.0, width);
        assert_elision_of(path, &fitted, 250.0);
        assert!(fitted.contains(r"Pictures\W"), "{fitted}");
        assert!(fitted.ends_with(r"2026年\1~7月"), "{fitted}");
    }

    #[test]
    fn never_splits_a_grapheme() {
        let path = r"C:\图片\👨‍👩‍👧‍👦家庭\2026年\1~7月";
        for available in (40..=320).step_by(10) {
            let fitted = fit_source_path(path, available as f32, width);
            assert_elision_of(path, &fitted, available as f32);
        }
    }

    #[test]
    fn fits_at_source_row_widths() {
        let minimum_panel_width = fit_source_path(LONG, 149.0, width);
        let maximum_panel_width = fit_source_path(LONG, 215.0, width);
        assert_elision_of(LONG, &minimum_panel_width, 149.0);
        assert_elision_of(LONG, &maximum_panel_width, 215.0);
        assert!(
            maximum_panel_width.chars().count() >= minimum_panel_width.chars().count(),
            "{maximum_panel_width:?} at 215px shows less than {minimum_panel_width:?} at 149px"
        );
    }

    #[test]
    fn shows_more_path_in_a_wider_row() {
        let mut previous = 0;
        for available in (30..=300).step_by(5) {
            let fitted = fit_source_path(LONG, available as f32, width);
            assert_elision_of(LONG, &fitted, available as f32);
            let kept = fitted.chars().count();
            assert!(
                kept >= previous,
                "{fitted:?} at {available} shows less than before"
            );
            previous = kept;
        }
    }
}
