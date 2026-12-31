#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[macro_use]
mod i18n;
mod catalog;
mod current_output;
mod layout;
mod platform;
mod render;
mod update;
mod version;
#[cfg(windows)]
mod window_placement;
mod worker;

use current_output::OutputMode;
use render::{Format, Options, PreviewTile};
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

use worker::{Browse, Event, ExclusionFilter, Settings, Task};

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

use serde_json::{Value, json};
use std::time::Instant;
use tauri::{Emitter, Manager};
#[derive(serde::Serialize)]
struct SourceInfo {
    recursive: bool,
    path: String,
    folder: bool,
    disabled: bool,
}
#[derive(serde::Serialize)]
struct LibraryImage {
    name: String,
    thumbnail: String,
    excluded: bool,
    excluded_by_folder: bool,
    row: i32,
    column: i32,
}
#[derive(serde::Serialize)]
struct HistoryGroup {
    generated_at: u64,
    source: catalog::GenerationSource,
    count: usize,
    photos: Vec<LibraryImage>,
}
#[derive(serde::Serialize)]
struct PreviewImage {
    missing: bool,
    name: String,
    excluded: bool,
    left: f32,
    top: f32,
    wide: f32,
    tall: f32,
}
fn encode(image: impl Into<image::DynamicImage>) -> String {
    use base64::Engine;
    let mut bytes = Vec::new();
    if image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 92)
        .encode_image(&image.into().to_rgb8())
        .is_err()
    {
        return String::new();
    }
    format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}
enum TimerMode {
    SingleShot,
    Repeated,
}
#[derive(Default)]
struct Timer {
    deadline: Cell<Option<Instant>>,
    repeat: Cell<Option<Duration>>,
    callback: RefCell<Option<Rc<dyn Fn()>>>,
}
impl Timer {
    fn start(&self, mode: TimerMode, d: Duration, f: impl Fn() + 'static) {
        self.deadline.set(Some(Instant::now() + d));
        self.repeat
            .set(matches!(mode, TimerMode::Repeated).then_some(d));
        self.callback.replace(Some(Rc::new(f)));
    }
    fn stop(&self) {
        self.deadline.set(None)
    }
    fn tick(&self) {
        if self.deadline.get().is_some_and(|d| d <= Instant::now()) {
            self.deadline
                .set(self.repeat.get().map(|d| Instant::now() + d));
            let f = self.callback.borrow().clone().unwrap();
            f()
        }
    }
}
fn tray_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    tauri::menu::MenuBuilder::new(app)
        .text(
            "restore",
            tr!(
                "打开壁纸拼贴",
                "Open Wallpaper Collage",
                "壁紙コラージュを開く"
            ),
        )
        .text("quit", tr!("退出", "Quit", "終了"))
        .build()
}
struct View {
    app: tauri::AppHandle,
    #[cfg(windows)]
    window_placement_path: PathBuf,
    values: RefCell<Value>,
    dirty: RefCell<std::collections::HashSet<String>>,
}
impl View {
    fn put(&self, key: &str, v: Value) {
        self.values.borrow_mut()[key] = v;
        self.dirty.borrow_mut().insert(key.to_owned());
    }
    fn localize(&self, preference: i18n::Language) {
        self.put("language", json!(preference as u8));
        self.put("locale", json!(i18n::locale()));
        let title = tr!("壁纸拼贴", "Wallpaper Collage", "壁紙コラージュ");
        if let Some(w) = self.app.get_webview_window("main") {
            let _ = w.set_title(title);
        }
        if let Some(t) = self.app.tray_by_id("tray") {
            let _ = t.set_tooltip(Some(title));
            if let Ok(menu) = tray_menu(&self.app) {
                let _ = t.set_menu(Some(menu));
            }
        }
    }
    fn window(&self) -> tauri::WebviewWindow {
        self.app.get_webview_window("main").unwrap()
    }
    fn show(&self) -> tauri::Result<()> {
        if let Some(w) = self.app.get_webview_window("main") {
            w.unminimize()?;
            return w.set_focus();
        }
        let builder =
            tauri::WebviewWindowBuilder::new(&self.app, "main", tauri::WebviewUrl::default())
                .title(tr!("壁纸拼贴", "Wallpaper Collage", "壁紙コラージュ"))
                .inner_size(1100., 740.)
                .min_inner_size(850., 580.);
        #[cfg(windows)]
        if let Ok(placement) =
            catalog::read_json::<window_placement::Placement>(&self.window_placement_path)
        {
            let window = builder.visible(false).build()?;
            if !placement.restore(&window) {
                window.show()?;
            }
            return Ok(());
        }
        builder.build()?;
        Ok(())
    }
    fn save_window_placement(&self) {
        #[cfg(windows)]
        if let Some(window) = self.app.get_webview_window("main")
            && let Some(placement) = window_placement::Placement::capture(&window)
            && let Err(error) = catalog::write_json(&self.window_placement_path, &placement)
        {
            eprintln!(
                "{}",
                tr_format!(
                    "无法保存窗口位置和大小 · {error}",
                    "Cannot save window placement · {error}",
                    "ウィンドウ位置を保存できません · {error}"
                )
            );
        }
    }
    fn tray(&self, visible: bool) -> tauri::Result<()> {
        self.app.tray_by_id("tray").unwrap().set_visible(visible)
    }
    fn set_status(&self, v: String) {
        self.put("status", json!(v))
    }
    fn get_status(&self) -> String {
        serde_json::from_value(self.values.borrow()["status"].clone()).unwrap_or_default()
    }
    fn set_preview(&self, v: String) {
        self.put("preview", json!(v))
    }
    fn set_has_preview(&self, v: bool) {
        self.put("has_preview", json!(v))
    }
    fn set_busy(&self, v: bool) {
        self.put("busy", json!(v))
    }
    fn get_busy(&self) -> bool {
        serde_json::from_value(self.values.borrow()["busy"].clone()).unwrap_or_default()
    }
    fn set_reading(&self, v: bool) {
        self.put("reading", json!(v))
    }
    fn get_reading(&self) -> bool {
        serde_json::from_value(self.values.borrow()["reading"].clone()).unwrap_or_default()
    }
    fn set_cancel_pending(&self, v: bool) {
        self.put("cancel_pending", json!(v))
    }
    fn get_cancel_pending(&self) -> bool {
        serde_json::from_value(self.values.borrow()["cancel_pending"].clone()).unwrap_or_default()
    }
    fn set_has_assets(&self, v: bool) {
        self.put("has_assets", json!(v))
    }
    fn set_photos(&self, v: Vec<LibraryImage>) {
        self.put("photos", json!(v))
    }
    fn set_preview_images(&self, v: Vec<PreviewImage>) {
        self.put("preview_images", json!(v))
    }
    fn set_preview_aspect(&self, v: f32) {
        self.put("preview_aspect", json!(v))
    }
    fn set_screen_page(&self, v: i32) {
        self.put("screen_page", json!(v))
    }
    fn get_screen_page(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["screen_page"].clone()).unwrap_or_default()
    }
    fn get_library_query(&self) -> String {
        serde_json::from_value(self.values.borrow()["library_query"].clone()).unwrap_or_default()
    }
    fn get_library_exclusion_filter(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["library_exclusion_filter"].clone())
            .unwrap_or_default()
    }
    fn set_library_rows(&self, v: i32) {
        self.put("library_rows", json!(v))
    }
    fn set_source_details(&self, v: Vec<SourceInfo>) {
        self.put("source_details", json!(v))
    }
    fn set_page(&self, v: i32) {
        self.put("page", json!(v))
    }
    fn get_page(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["page"].clone()).unwrap_or_default()
    }
    fn get_history_page(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["history_page"].clone()).unwrap_or_default()
    }
    fn get_history_query(&self) -> String {
        serde_json::from_value(self.values.borrow()["history_query"].clone()).unwrap_or_default()
    }
    fn set_pages(&self, v: i32) {
        self.put("pages", json!(v))
    }
    fn set_minimum_count(&self, v: i32) {
        self.put("minimum_count", json!(v))
    }
    fn set_maximum_count(&self, v: i32) {
        self.put("maximum_count", json!(v))
    }
    fn set_close_behavior(&self, v: i32) {
        self.put("close_behavior", json!(v))
    }
    fn get_close_behavior(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["close_behavior"].clone()).unwrap_or_default()
    }
    fn set_schedule_enabled(&self, v: bool) {
        self.put("schedule_enabled", json!(v))
    }
    fn get_schedule_enabled(&self) -> bool {
        serde_json::from_value(self.values.borrow()["schedule_enabled"].clone()).unwrap_or_default()
    }
    fn set_schedule_apply(&self, v: bool) {
        self.put("schedule_apply", json!(v))
    }
    fn get_schedule_apply(&self) -> bool {
        serde_json::from_value(self.values.borrow()["schedule_apply"].clone()).unwrap_or_default()
    }
    fn set_schedule_minutes(&self, v: String) {
        self.put("schedule_minutes", json!(v))
    }
    fn get_schedule_minutes(&self) -> String {
        serde_json::from_value(self.values.borrow()["schedule_minutes"].clone()).unwrap_or_default()
    }
    fn set_schedule_directory(&self, v: String) {
        self.put("schedule_directory", json!(v))
    }
    fn set_current_output_directory(&self, v: String) {
        self.put("current_output_directory", json!(v))
    }
    fn set_include_source_output(&self, v: bool) {
        self.put("include_source_output", json!(v))
    }
    fn get_include_source_output(&self) -> bool {
        serde_json::from_value(self.values.borrow()["include_source_output"].clone())
            .unwrap_or_default()
    }
    fn set_current_output_mode_index(&self, v: i32) {
        self.put("current_output_mode_index", json!(v))
    }
    fn get_current_output_mode_index(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["current_output_mode_index"].clone())
            .unwrap_or_default()
    }
    fn set_startup_enabled(&self, v: bool) {
        self.put("startup_enabled", json!(v))
    }
    fn get_startup_enabled(&self) -> bool {
        serde_json::from_value(self.values.borrow()["startup_enabled"].clone()).unwrap_or_default()
    }
    fn set_gap(&self, v: i32) {
        self.put("gap", json!(v))
    }
    fn set_emphasis(&self, v: i32) {
        self.put("emphasis", json!(v))
    }
    fn set_background_index(&self, v: i32) {
        self.put("background_index", json!(v))
    }
    fn set_crop(&self, v: bool) {
        self.put("crop", json!(v))
    }
    fn set_format_index(&self, v: i32) {
        self.put("format_index", json!(v))
    }
    fn get_format_index(&self) -> i32 {
        serde_json::from_value(self.values.borrow()["format_index"].clone()).unwrap_or_default()
    }
    fn set_output_width(&self, v: String) {
        self.put("output_width", json!(v))
    }
    fn get_output_width(&self) -> String {
        serde_json::from_value(self.values.borrow()["output_width"].clone()).unwrap_or_default()
    }
    fn set_output_height(&self, v: String) {
        self.put("output_height", json!(v))
    }
    fn get_output_height(&self) -> String {
        serde_json::from_value(self.values.borrow()["output_height"].clone()).unwrap_or_default()
    }
    fn set_resolution(&self, v: String) {
        self.put("resolution", json!(v))
    }
    fn set_app_version(&self, v: String) {
        self.put("app_version", json!(v))
    }
    fn set_update_checking(&self, v: bool) {
        self.put("update_checking", json!(v))
    }
    fn set_update_available(&self, v: bool) {
        self.put("update_available", json!(v))
    }
    fn set_update_status(&self, v: String) {
        self.put("update_status", json!(v))
    }
}
enum Message {
    Action(String, Value, Value),
}
#[tauri::command]
fn action(
    sender: tauri::State<Sender<Message>>,
    name: String,
    value: Value,
    patch: Value,
) -> Result<(), String> {
    sender
        .send(Message::Action(name, value, patch))
        .map_err(|e| e.to_string())
}
fn send(app: &tauri::AppHandle, name: &str) {
    let _ =
        app.state::<Sender<Message>>()
            .send(Message::Action(name.into(), Value::Null, Value::Null));
}
fn main() {
    let (tx, rx) = channel::<Message>();
    tauri::Builder::default()
        .manage(tx)
        .invoke_handler(tauri::generate_handler![action])
        .setup(move |app| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
            let menu = tray_menu(app.handle())?;
            let tray = TrayIconBuilder::with_id("tray")
                .icon(app.default_window_icon().unwrap().clone())
                .tooltip(tr!("壁纸拼贴", "Wallpaper Collage", "壁紙コラージュ"))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|a, e| send(a, e.id().as_ref()))
                .on_tray_icon_event(|t, e| {
                    if matches!(
                        e,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        send(t.app_handle(), "restore")
                    }
                })
                .build(app)?;
            tray.set_visible(std::env::args_os().any(|a| a == "--tray"))?;
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let result = run(handle.clone(), rx);
                if let Err(e) = result {
                    eprintln!("{e}");
                    handle.exit(1)
                } else {
                    handle.exit(0)
                }
            });
            Ok(())
        })
        .on_window_event(|w, e| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                send(w.app_handle(), "close")
            }
        })
        .build(tauri::generate_context!())
        .unwrap()
        .run(|_, e| {
            if let tauri::RunEvent::ExitRequested {
                api, code: None, ..
            } = e
            {
                api.prevent_exit()
            }
        });
}

fn run(app_handle: tauri::AppHandle, rx: Receiver<Message>) -> Result<(), tauri::Error> {
    let data = std::env::var_os("LOCALAPPDATA")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(DATA_SUBDIRECTORY);
    #[cfg(windows)]
    let (_instance, storage_warning) = match platform::instance_lock(&data) {
        Ok(file) => (
            Some(file),
            import_legacy_data(&data, platform::legacy_data_directories())
                .err()
                .map(|error| (true, error.to_string())),
        ),
        Err(error) if error.raw_os_error() == Some(32) => return Ok(()),
        Err(error) => (None, Some((false, error.to_string()))),
    };
    let mut settings: Settings =
        catalog::read_json(&data.join("settings.json")).unwrap_or_default();
    i18n::apply(settings.language);
    settings.options = settings.options.sanitize();
    settings.random_schedule.minutes = settings.random_schedule.minutes.clamp(1, 1440);
    settings.schedule.minutes = settings.schedule.minutes.clamp(1, 1440);
    let (hotkey, hotkey_events) = platform::Hotkey::start(settings.hotkey.clone());

    let ui = Rc::new(View {
        app: app_handle.clone(),
        #[cfg(windows)]
        window_placement_path: data.join("window-placement.json"),
        values: RefCell::new(json!({"status":tr!("就绪", "Ready", "準備完了")})),
        dirty: Default::default(),
    });
    ui.localize(settings.language);
    ui.set_app_version(version::DISPLAY.into());
    ui.put("hotkey", json!(settings.hotkey.clone()));
    #[cfg(windows)]
    if let Some((importing, error)) = storage_warning {
        ui.set_status(if importing {
            tr_format!(
                "无法导入旧设置 · {error}",
                "Cannot import old settings · {error}",
                "以前の設定を取り込めません · {error}"
            )
        } else {
            tr_format!(
                "无法写入默认数据目录 · {error}",
                "Cannot write to default data folder · {error}",
                "既定のデータフォルダーに書き込めません · {error}"
            )
        });
    }
    let lock_conflict = settings.sync_lock_screen && settings.set_lock_screen(false, true);
    let starting_hidden = std::env::args_os().any(|arg| arg == "--tray");
    let (tasks, events, stop_reading) = worker::start(data, settings.clone());
    let (update_tasks, update_results) = channel();
    let controller = Rc::new(Controller {
        ui: ui.clone(),
        tasks,
        events,
        stop_reading,
        update_tasks,
        update_results,
        update_checking: Cell::new(false),
        settings: RefCell::new(settings),
        photos: RefCell::new(Vec::new()),
        history_batch_paths: RefCell::new(Vec::new()),
        history_photo_paths: RefCell::new(Vec::new()),
        preview_tiles: RefCell::new(Vec::new()),
        hidden: Cell::new(starting_hidden),
        loaded: Cell::new(false),
        refresh_on_restore: Cell::new(false),
        browse_on_finish: Cell::new(None),
        library_page_size: Cell::new(catalog::PAGE_SIZE),
        scheduled_in_progress: Cell::new(false),
        output_pending: Cell::new(None),
        pending_saves: Cell::new(0),
        output_error: Cell::new(None),
        quit_pending: Cell::new(false),
        seed: Cell::new(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64,
        ),
        timer: Timer::default(),
        schedule_timer: Timer::default(),
        random_timer: Timer::default(),
        release_timer: Timer::default(),
        update_timer: Timer::default(),
        update_poll: Timer::default(),
    });
    controller.show_sources();
    controller.show_options();
    controller.show_schedule();
    controller.show_current_output();
    if lock_conflict {
        ui.put("lock_conflict", json!("random"));
        controller.save_preferences();
    }
    ui.set_close_behavior(if controller.settings.borrow().close_to_tray {
        1
    } else {
        0
    });
    ui.set_startup_enabled(platform::startup_enabled());
    ui.put(
        "compress_copy",
        json!(controller.settings.borrow().compress_copy),
    );
    ui.put(
        "copy_limit_mb",
        json!(controller.settings.borrow().copy_limit_mb),
    );

    ui.set_format_index(match controller.settings.borrow().format {
        Format::Png => 0,
        Format::Jpeg => 1,
        Format::WebP => 2,
    });

    controller.arm_schedule(false);
    controller.arm_schedule(true);
    controller.arm_updates();
    if !starting_hidden {
        ui.show()?;
    }
    let scan_on_startup = {
        let settings = controller.settings.borrow();
        settings.sync_lock_screen
            || settings.current_output.directory.is_some()
            || (!starting_hidden && !settings.sources.is_empty())
    };
    if scan_on_startup {
        controller.scan();
    }

    let mut pending_delete = None;
    loop {
        let app = &controller;
        let timers = [
            &app.timer,
            &app.schedule_timer,
            &app.random_timer,
            &app.release_timer,
            &app.update_timer,
            &app.update_poll,
        ];
        let wait = timers
            .iter()
            .filter_map(|t| t.deadline.get())
            .min()
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(3600))
            .min(Duration::from_millis(100));
        match rx.recv_timeout(wait) {
            Ok(Message::Action(action, value, patch)) => {
                if let Some(fields) = patch.as_object() {
                    for (key, v) in fields {
                        if matches!(
                            key.as_str(),
                            "library_query"
                                | "history_query"
                                | "library_exclusion_filter"
                                | "schedule_minutes"
                                | "schedule_enabled"
                                | "compress_copy"
                                | "schedule_apply"
                                | "include_source_output"
                                | "current_output_mode_index"
                                | "startup_enabled"
                                | "close_behavior"
                                | "hotkey"
                                | "output_width"
                                | "output_height"
                                | "format_index"
                                | "panel"
                        ) {
                            ui.put(key, v.clone())
                        }
                    }
                }
                let n = value.as_i64().unwrap_or_default() as i32;
                match action.as_str() {
                    "init" => {
                        let _ = app_handle.emit("state", &*ui.values.borrow());
                    }
                    "close" => {
                        if app.settings.borrow().close_to_tray {
                            app.hide_window()
                        } else {
                            app.request_quit()
                        }
                    }
                    "restore" => app.restore_window(),
                    "hotkey_recording_started" => {
                        if let Err(error) = hotkey.suspend() {
                            ui.set_status(tr_format!(
                                "无法开始录制快捷键：{error}",
                                "Cannot record shortcut: {error}",
                                "ショートカットを記録できません：{error}"
                            ));
                        }
                    }
                    "hotkey_recording_cancelled" => {
                        if let Err(error) = hotkey.resume() {
                            ui.set_status(tr_format!(
                                "无法恢复快捷键：{error}",
                                "Cannot restore shortcut: {error}",
                                "ショートカットを復元できません：{error}"
                            ));
                        }
                    }
                    "hotkey_changed" => {
                        if let Some(value) = value.as_str() {
                            match hotkey.set(value.to_owned()) {
                                Ok(()) => {
                                    app.settings.borrow_mut().hotkey = value.to_owned();
                                    ui.put("hotkey", json!(value));
                                    app.save_preferences();
                                }
                                Err(error) => {
                                    ui.set_status(tr_format!(
                                        "快捷键注册失败：{error}",
                                        "Cannot register shortcut: {error}",
                                        "ショートカットを登録できません：{error}"
                                    ));
                                }
                            }
                        }
                    }
                    "quit" => app.request_quit(),
                    "dismiss_output_conflict" => ui.put("output_conflict", json!(false)),
                    "cancel_delete" | "confirm_delete" => {
                        ui.put("delete_path", Value::Null);
                        if let Some(path) = pending_delete.take()
                            && action == "confirm_delete"
                        {
                            app.dispatch(
                                Task::Recycle(path),
                                tr!(
                                    "正在移入回收站…",
                                    "Moving to Recycle Bin…",
                                    "ごみ箱に移動中…"
                                ),
                            );
                        }
                    }
                    "copy_library_photo"
                    | "copy_history_photo"
                    | "copy_preview_photo"
                    | "delete_library_photo"
                    | "delete_history_photo"
                    | "delete_preview_photo" => {
                        let path = match action.as_str() {
                            "copy_library_photo" | "delete_library_photo" => app
                                .photos
                                .borrow()
                                .get(n as usize)
                                .map(|photo| photo.path.clone()),
                            "copy_history_photo" | "delete_history_photo" => {
                                app.history_photo_path(n as usize)
                            }
                            _ => app
                                .preview_tiles
                                .borrow()
                                .get(n as usize)
                                .map(|photo| photo.path.clone()),
                        };
                        if let Some(path) = path {
                            if action.starts_with("delete_") {
                                if !ui.get_busy() && pending_delete.is_none() {
                                    ui.put("delete_path", json!(platform::display_path(&path)));
                                    pending_delete = Some(path);
                                }
                            } else {
                                let handle = ui.app.clone();
                                let limit = {
                                    let settings = app.settings.borrow();
                                    settings.compress_copy.then_some(settings.copy_limit_mb)
                                };
                                tauri::async_runtime::spawn_blocking(move || {
                                    let status = match platform::copy_image(&path, limit) {
                                        Ok(()) => tr!(
                                            "已复制图片",
                                            "Image copied",
                                            "画像をコピーしました"
                                        )
                                        .to_string(),
                                        Err(error) => tr_format!(
                                            "复制图片失败：{error}",
                                            "Copy failed: {error}",
                                            "コピーに失敗しました：{error}"
                                        ),
                                    };
                                    let _ = handle.emit("state", json!({"status":status}));
                                });
                            }
                        }
                    }
                    "add_folder" => app.choose_sources(true),
                    "add_files" => app.choose_sources(false),
                    "remove_source" => {
                        let index = n;
                        app.remove_source(index)
                    }
                    "toggle_source" => {
                        let index = n;
                        app.toggle_source(index)
                    }
                    "open_source" => {
                        let index = n;
                        {
                            if let Some(path) = app.settings.borrow().sources.get(index as usize) {
                                app.reveal_path(path);
                            }
                        }
                    }
                    "refresh" => app.scan(),
                    "cancel_read" => app.cancel_read(),
                    "toggle_recursion" if !ui.get_busy() => {
                        let mut settings = app.settings.borrow_mut();
                        if let Some(path) = settings.sources.get(n as usize).cloned() {
                            if !settings.recursion_exceptions.remove(&path) {
                                settings.recursion_exceptions.insert(path);
                            }
                            drop(settings);
                            app.show_sources();
                            app.scan();
                        }
                    }
                    "change_page" => {
                        if ui.get_busy() {
                            app.browse_on_finish.set(Some(n));
                        } else {
                            app.browse(n);
                        }
                    }
                    "history_page" => {
                        let page = n.max(0);
                        if ui.get_busy() {
                            app.browse_on_finish.set(Some(page));
                        } else {
                            app.load_history(page as usize);
                        }
                    }
                    "resize_library" if ui.get_screen_page() == 1 => {
                        let size = n.clamp(1, 256) as usize;
                        if app.library_page_size.replace(size) != size {
                            let values = ui.values.borrow();
                            let displayed_size = values["library_page_size"]
                                .as_u64()
                                .unwrap_or(catalog::PAGE_SIZE as u64)
                                as usize;
                            drop(values);
                            let page =
                                (ui.get_page().max(0) as usize * displayed_size / size) as i32;
                            if ui.get_busy() {
                                app.browse_on_finish.set(Some(page));
                            } else {
                                app.browse(page);
                            }
                        }
                    }
                    "open_page" => {
                        let page = n;
                        app.open_page(page)
                    }
                    "toggle_photo" => {
                        let index = n;
                        app.toggle_photo(index)
                    }
                    "reveal_library_photo" => {
                        let index = n;
                        {
                            if let Some(photo) = app.photos.borrow().get(index as usize) {
                                app.reveal_path(&photo.path);
                            }
                        }
                    }
                    "reveal_history_photo" => {
                        if let Some(path) = app.history_photo_path(n as usize) {
                            app.reveal_path(&path);
                        }
                    }
                    "replay_history" => app.replay_history(n as usize),
                    "regenerate" => {
                        app.next_seed();
                        app.generate(catalog::GenerationSource::Manual);
                    }
                    "change_minimum_count" => {
                        let count = n;
                        app.change_options(|opts| opts.minimum_count = count as usize)
                    }
                    "change_maximum_count" => {
                        let count = n;
                        app.change_options(|opts| opts.maximum_count = count as usize)
                    }
                    "change_gap" => {
                        let gap = n;
                        app.change_options(|opts| opts.gap = gap as u32)
                    }
                    "change_single_probability" => {
                        app.change_options(|opts| opts.single_probability = n.clamp(0, 100) as u32)
                    }
                    "change_emphasis" => {
                        let emphasis = n;
                        app.change_options(|opts| opts.emphasis = emphasis as u32)
                    }
                    "change_background" => {
                        let color = n;
                        app.change_options(|opts| opts.background = color as usize)
                    }
                    "change_crop" => {
                        let crop = value.as_bool().unwrap_or_default();
                        app.change_options(|opts| opts.crop = crop)
                    }
                    "change_size" => app.change_size(),
                    "use_monitor_size" => app.use_monitor(),
                    "format_changed" => app.change_format(),
                    "save_wallpaper" => app.save(),
                    "set_wallpaper" => app.dispatch(
                        Task::Apply,
                        tr!("正在设置桌面壁纸…", "Setting wallpaper…", "壁紙を設定中…"),
                    ),
                    "reveal_preview_photo" => {
                        let index = n;
                        app.reveal_photo(index)
                    }
                    "toggle_preview_photo" => {
                        let index = n;
                        app.toggle_preview(index)
                    }
                    "language_changed" => {
                        let language = match n {
                            0 => i18n::Language::Auto,
                            1 => i18n::Language::Zh,
                            2 => i18n::Language::En,
                            3 => i18n::Language::Ja,
                            _ => continue,
                        };
                        app.settings.borrow_mut().language = language;
                        i18n::apply(language);
                        ui.localize(language);
                        ui.set_update_status(String::new());
                        app.save_preferences();
                    }
                    "compress_copy_changed" => {
                        app.settings.borrow_mut().compress_copy =
                            ui.values.borrow()["compress_copy"] == true;
                        app.save_preferences();
                    }
                    "copy_limit_changed" if (1..=1024).contains(&n) => {
                        app.settings.borrow_mut().copy_limit_mb = n as u32;
                        ui.put("copy_limit_mb", json!(n));
                        app.save_preferences();
                    }
                    "close_behavior_changed" => {
                        app.settings.borrow_mut().close_to_tray =
                            app.ui().get_close_behavior() == 1;
                        app.save_preferences();
                    }
                    "random_changed" => {
                        {
                            let mut settings = app.settings.borrow_mut();
                            let random = &mut settings.random_schedule;
                            if let Some(enabled) = patch["random_enabled"].as_bool() {
                                random.enabled = enabled;
                            }
                            if let Some(minutes @ 1..=1440) = patch["random_minutes"].as_u64() {
                                random.minutes = minutes as u32;
                            }
                            if let Some(include) = patch["random_sources"].as_bool() {
                                random.output.include_sources = include;
                            }
                            if let Some(index) = patch["random_mode"].as_i64() {
                                random.output.mode = if index == 0 {
                                    OutputMode::Copy
                                } else {
                                    OutputMode::HardLink
                                };
                            }
                        }
                        app.commit_schedule(true);
                    }
                    "pick_random_directory" => app.pick_current_output_directory(true),
                    "clear_random_directory" => {
                        app.settings.borrow_mut().random_schedule.output.directory = None;
                        app.commit_schedule(true);
                    }
                    "run_random_now" => app.run_scheduled(true),
                    "schedule_enabled_changed" => {
                        app.settings.borrow_mut().schedule.enabled =
                            app.ui().get_schedule_enabled();
                        app.commit_schedule(false);
                    }
                    "schedule_apply_changed" => {
                        app.settings.borrow_mut().schedule.apply = app.ui().get_schedule_apply();
                        app.commit_schedule(false);
                    }
                    "schedule_interval_changed" => app.update_schedule_interval(),
                    "pick_schedule_directory" => app.pick_schedule_directory(),
                    "clear_schedule_directory" => {
                        app.settings.borrow_mut().schedule.directory = None;
                        app.commit_schedule(false);
                    }
                    "run_schedule_now" => app.run_scheduled(false),
                    "dismiss_lock_conflict" => ui.put("lock_conflict", json!(null)),
                    "sync_lock_screen_changed" | "random_lock_screen_changed" => {
                        let random = action == "random_lock_screen_changed";
                        let key = if random {
                            "random_lock_screen"
                        } else {
                            "sync_lock_screen"
                        };
                        if let Some(enabled) = patch[key].as_bool() {
                            let conflict =
                                app.settings.borrow_mut().set_lock_screen(random, enabled);
                            if conflict {
                                ui.put(
                                    "lock_conflict",
                                    json!(if random { "current" } else { "random" }),
                                );
                            }
                            app.show_current_output();
                            if random || conflict {
                                app.commit_schedule(true);
                            } else {
                                app.save_preferences();
                            }
                        }
                    }
                    "pick_current_output_directory" => app.pick_current_output_directory(false),
                    "clear_current_output_directory" => {
                        app.settings.borrow_mut().current_output.directory = None;
                        app.commit_current_output();
                    }
                    "include_source_output_changed" => {
                        app.settings.borrow_mut().current_output.include_sources =
                            app.ui().get_include_source_output();
                        app.commit_current_output();
                    }
                    "current_output_mode_changed" => {
                        app.settings.borrow_mut().current_output.mode =
                            match app.ui().get_current_output_mode_index() {
                                0 => OutputMode::Copy,
                                _ => OutputMode::HardLink,
                            };
                        app.commit_current_output();
                    }
                    "startup_changed" => app.update_startup(),
                    "check_update" => app.start_update_check(true),
                    "open_repository" => app.open_repository(),
                    "open_release_page" => app.open_release_page(),

                    _ => {}
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
        while let Ok(event) = hotkey_events.try_recv() {
            match event {
                platform::HotkeyEvent::Triggered => app.restore_window(),
                platform::HotkeyEvent::RegistrationFailed(error) => {
                    ui.set_status(tr_format!(
                        "快捷键注册失败：{error}",
                        "Cannot register shortcut: {error}",
                        "ショートカットを登録できません：{error}"
                    ));
                }
            }
        }
        for timer in timers {
            timer.tick()
        }
        let dirty = ui.dirty.take();
        if !dirty.is_empty() && !app.hidden.get() {
            let values = ui.values.borrow();
            let delta: serde_json::Map<_, _> = dirty
                .into_iter()
                .map(|k| (k.to_owned(), values[k].clone()))
                .collect();
            let _ = app_handle.emit("state", delta);
        }
    }
    Ok(())
}
struct LibraryPhoto {
    path: PathBuf,
    excluded_by_folder: bool,
}

struct Controller {
    ui: Rc<View>,
    tasks: Sender<Task>,
    events: Receiver<Event>,
    stop_reading: Arc<AtomicBool>,
    update_tasks: Sender<UpdateResult>,
    update_results: Receiver<UpdateResult>,
    update_checking: Cell<bool>,
    settings: RefCell<Settings>,
    photos: RefCell<Vec<LibraryPhoto>>,
    history_batch_paths: RefCell<Vec<Vec<PathBuf>>>,
    history_photo_paths: RefCell<Vec<PathBuf>>,
    preview_tiles: RefCell<Vec<PreviewTile>>,
    hidden: Cell<bool>,
    loaded: Cell<bool>,
    refresh_on_restore: Cell<bool>,
    browse_on_finish: Cell<Option<i32>>,
    library_page_size: Cell<usize>,
    scheduled_in_progress: Cell<bool>,
    output_pending: Cell<Option<u64>>,
    pending_saves: Cell<usize>,
    output_error: Cell<Option<String>>,
    quit_pending: Cell<bool>,
    seed: Cell<u64>,
    timer: Timer,
    schedule_timer: Timer,
    random_timer: Timer,
    release_timer: Timer,
    update_timer: Timer,
    update_poll: Timer,
}

impl Controller {
    fn ui(&self) -> Rc<View> {
        self.ui.clone()
    }
    fn show_sources(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        let mut details = Vec::with_capacity(settings.sources.len());
        for source in &settings.sources {
            let disabled = settings.disabled_folders.contains(source);
            let absolute = std::path::absolute(source).ok();
            details.push(SourceInfo {
                path: absolute
                    .as_deref()
                    .unwrap_or(source)
                    .to_string_lossy()
                    .as_ref()
                    .into(),
                folder: source.is_dir(),
                recursive: settings.recursive ^ settings.recursion_exceptions.contains(source),
                disabled,
            });
        }
        ui.set_source_details(details);
    }

    fn show_options(&self) {
        let ui = self.ui();
        let options = self.settings.borrow().options;
        ui.set_minimum_count(options.minimum_count as i32);
        ui.set_maximum_count(options.maximum_count as i32);
        ui.set_gap(options.gap as i32);
        ui.put("single_probability", json!(options.single_probability));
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
            ui.set_status(
                tr!(
                    "图片处理线程已经停止",
                    "Image processing stopped",
                    "画像処理が停止しました"
                )
                .into(),
            );
            return;
        }
        ui.set_busy(true);
        ui.set_reading(reading);
        ui.set_status(status.into());
        self.poll_worker();
    }

    fn poll_worker(self: &Rc<Self>) {
        let controller = Rc::downgrade(self);
        self.timer
            .start(TimerMode::Repeated, Duration::from_millis(30), move || {
                if let Some(controller) = controller.upgrade() {
                    controller.receive();
                }
            });
    }

    fn cancel_read(&self) {
        let ui = self.ui();
        if ui.get_reading() && !self.stop_reading.swap(true, Ordering::Relaxed) {
            ui.set_cancel_pending(true);
            ui.set_status(tr!("正在停止读取…", "Stopping…", "読み込みを停止中…").into());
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
                    recursion_exceptions,
                    recursive,
                }) => {
                    {
                        let mut settings = self.settings.borrow_mut();
                        settings.sources = sources;
                        settings.disabled_folders = disabled_folders;
                        settings.recursion_exceptions = recursion_exceptions;
                        settings.recursive = recursive;
                    }
                    self.show_sources();
                    if self.scheduled_in_progress.replace(false) {
                        self.show_schedule_result(worker::read_cancelled());
                    }
                    ui.set_status(worker::read_cancelled().into());
                    ui.set_busy(false);
                }
                Ok(Event::Library {
                    photos,
                    page,
                    page_size,
                    pages,
                    total,
                    matched,
                    ready,
                    skipped,
                }) => {
                    if !self.hidden.get() && ui.get_screen_page() == 1 {
                        self.photos.replace(
                            photos
                                .iter()
                                .map(|photo| LibraryPhoto {
                                    path: photo.path.clone(),
                                    excluded_by_folder: photo.excluded_by_folder,
                                })
                                .collect(),
                        );
                    }
                    let mut entries = Vec::new();
                    let displayed = photos.len();
                    for (index, photo) in photos.into_iter().enumerate() {
                        if self.hidden.get() || ui.get_screen_page() != 1 {
                            break;
                        }
                        let thumbnail = photo.pixels.map(encode).unwrap_or_default();
                        entries.push(LibraryImage {
                            name: photo.name.into(),
                            thumbnail,
                            excluded: photo.excluded,
                            excluded_by_folder: photo.excluded_by_folder,
                            row: (index / 6) as i32,
                            column: (index % 6) as i32,
                        });
                    }

                    ui.set_library_rows(entries.len().div_ceil(6) as i32);
                    ui.set_photos(entries);
                    ui.set_page(page as i32);
                    ui.put("library_page_size", json!(page_size));
                    ui.set_pages(pages as i32);
                    ui.set_has_assets(ready > 0);
                    let start = page * page_size;
                    ui.put("library_counts", json!({ "start":start+1,"end":start+displayed,"matched":matched,"ready":ready,"total":total,"skipped":skipped }));
                }
                Ok(Event::History {
                    batches,
                    page,
                    pages,
                    filtered,
                }) => {
                    if !self.hidden.get() && ui.get_screen_page() == 4 {
                        let mut paths = Vec::with_capacity(batches.len());
                        let mut photo_paths = Vec::new();
                        let groups: Vec<_> = batches
                            .into_iter()
                            .map(|batch| {
                                let count = batch.paths.len();
                                paths.push(batch.paths);
                                let photos: Vec<_> = batch
                                    .photos
                                    .into_iter()
                                    .map(|photo| {
                                        photo_paths.push(photo.path);
                                        LibraryImage {
                                            name: photo.name,
                                            thumbnail: photo.pixels.map(encode).unwrap_or_default(),
                                            excluded: false,
                                            excluded_by_folder: false,
                                            row: 0,
                                            column: 0,
                                        }
                                    })
                                    .collect();
                                HistoryGroup {
                                    generated_at: batch.generated_at,
                                    source: batch.source,
                                    count,
                                    photos,
                                }
                            })
                            .collect();
                        self.history_batch_paths.replace(paths);
                        self.history_photo_paths.replace(photo_paths);
                        ui.put("history_groups", json!(groups));
                        ui.put("history_page", json!(page));
                        ui.put("history_pages", json!(pages));
                        ui.put("history_filtered", json!(filtered));
                    }
                }
                Ok(Event::Preview {
                    image,
                    tiles,
                    count,
                    portraits,
                    status,
                }) => {
                    let scheduled = self.scheduled_in_progress.replace(false);
                    if scheduled || self.hidden.get() {
                        self.show_schedule_result(&status);
                    }
                    if scheduled
                        && ui.get_screen_page() == 4
                        && self.browse_on_finish.get().is_none()
                    {
                        self.browse_on_finish.set(Some(ui.get_history_page()));
                    }
                    if self.hidden.get() {
                        self.refresh_on_restore.set(true);
                    } else {
                        ui.set_has_preview(image.is_some());
                        let options = self.settings.borrow().options;
                        ui.set_preview_aspect(options.width as f32 / options.height as f32);
                        let preview = image.map(encode).unwrap_or_default();
                        ui.set_preview(preview);
                        ui.put(
                            "preview_counts",
                            json!({ "count":count,"portraits":portraits }),
                        );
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
                Ok(Event::PreferencesSaved(result)) => {
                    self.pending_saves.set(self.pending_saves.get() - 1);
                    match result {
                        Err(error) => ui.set_status(error),
                        Ok(()) if !ui.get_busy() && self.pending_saves.get() == 0 => {
                            ui.set_status(
                                tr!("设置已保存", "Settings saved", "設定を保存しました").into(),
                            );
                        }
                        Ok(()) => {}
                    }
                }
                Ok(Event::Recycled(path)) => {
                    for tile in self.preview_tiles.borrow_mut().iter_mut() {
                        if tile.path == path {
                            tile.missing = true;
                        }
                    }
                    self.show_preview_menu();
                    for batch in self.history_batch_paths.borrow_mut().iter_mut() {
                        batch.retain(|p| p != &path);
                    }
                    let mut state = ui.values.borrow_mut();
                    if let Some(photos) = state["photos"].as_array_mut() {
                        for (photo, entry) in photos.iter_mut().zip(self.photos.borrow().iter()) {
                            if entry.path == path {
                                photo["missing"] = json!(true);
                                ui.dirty.borrow_mut().insert("photos".into());
                            }
                        }
                    }
                    if let Some(groups) = state["history_groups"].as_array_mut() {
                        let paths = self.history_photo_paths.borrow();
                        let mut paths = paths.iter();
                        for group in groups {
                            if let Some(photos) = group["photos"].as_array_mut() {
                                for photo in photos {
                                    if paths.next() == Some(&path) {
                                        photo["missing"] = json!(true);
                                        ui.dirty.borrow_mut().insert("history_groups".into());
                                    }
                                }
                            }
                        }
                    }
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
                    self.pending_saves.set(0);
                    ui.set_status(
                        tr!(
                            "图片处理线程已经停止",
                            "Image processing stopped",
                            "画像処理が停止しました"
                        )
                        .into(),
                    );
                    ui.set_busy(false);
                    self.output_pending.set(None);
                    break;
                }
            }
        }
        if !ui.get_busy() {
            let writes_pending = self.writes_pending();
            if !writes_pending {
                self.timer.stop();
                if self.hidden.get() {
                    let _ = self.tasks.send(Task::Release);
                }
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
            let browse = self.browse_on_finish.take();
            if self.quit_pending.get() {
                if !writes_pending {
                    let _ = self.ui().app.exit(0);
                }
            } else if !self.hidden.get() && !cancelled {
                if self.refresh_on_restore.replace(false) {
                    self.restore_preview();
                } else if let Some(page) = browse {
                    self.load_page(page);
                }
            }
        }
    }

    fn browse_request(&self, page: i32) -> Option<Browse> {
        let ui = self.ui();
        (ui.get_screen_page() == 1 && !self.hidden.get()).then(|| Browse {
            page: page.max(0) as usize,
            page_size: Some(self.library_page_size.get()),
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
            self.dispatch(
                Task::Browse(browse),
                tr!(
                    "正在读取图片库…",
                    "Loading library…",
                    "ライブラリを読み込み中…"
                ),
            );
        }
    }

    fn load_page(self: &Rc<Self>, page: i32) {
        match self.ui().get_screen_page() {
            1 => self.browse(page),
            4 => self.load_history(page.max(0) as usize),
            _ => {}
        }
    }

    fn load_history(self: &Rc<Self>, page: usize) {
        let ui = self.ui();
        if !self.hidden.get() && ui.get_screen_page() == 4 {
            self.dispatch(
                Task::History {
                    page,
                    query: ui.get_history_query(),
                },
                tr!("正在读取历史图片…", "Loading history…", "履歴を読み込み中…"),
            );
        }
    }

    fn history_photo_path(&self, index: usize) -> Option<PathBuf> {
        self.history_photo_paths.borrow().get(index).cloned()
    }

    fn replay_history(self: &Rc<Self>, index: usize) {
        let ui = self.ui();
        if ui.get_screen_page() != 4 || ui.get_busy() {
            return;
        }
        let Some(paths) = self.history_batch_paths.borrow().get(index).cloned() else {
            return;
        };
        self.loaded.set(true);
        self.open_page(0);
        self.dispatch(
            Task::ReplayHistory {
                paths,
                seed: self.next_seed(),
            },
            tr!(
                "正在重新拼贴历史图片…",
                "Rebuilding collage from history…",
                "履歴から再作成中…"
            ),
        );
    }

    fn open_page(self: &Rc<Self>, page: i32) {
        let ui = self.ui();
        let previous = ui.get_screen_page();
        if previous == page {
            return;
        }
        ui.set_screen_page(page);
        if previous == 1 && page != 1 {
            self.photos.borrow_mut().clear();
            ui.set_photos(vec![]);
        }
        if previous == 4 && page != 4 {
            self.history_batch_paths.borrow_mut().clear();
            self.history_photo_paths.borrow_mut().clear();
            ui.put("history_groups", json!([]));
        }
        if page == 1 {
            if ui.get_busy() {
                self.browse_on_finish.set(Some(ui.get_page()));
            } else {
                self.browse(ui.get_page());
            }
        } else if page == 4 {
            if ui.get_busy() {
                self.browse_on_finish.set(Some(ui.get_history_page()));
            } else {
                self.load_history(ui.get_history_page().max(0) as usize);
            }
        }
    }

    fn show_preview_menu(&self) {
        let settings = self.settings.borrow();
        let images: Vec<_> = self
            .preview_tiles
            .borrow()
            .iter()
            .map(|tile| PreviewImage {
                missing: tile.missing,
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
        self.ui().set_preview_images(images);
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
            tr!("保存排除项…", "Saving exclusions…", "除外設定を保存中…")
        } else {
            tr!("保存恢复项…", "Restoring images…", "除外の解除を保存中…")
        });
    }

    fn reveal_photo(&self, index: i32) {
        if let Some(tile) = self.preview_tiles.borrow().get(index as usize) {
            self.reveal_path(&tile.path);
        }
    }

    fn reveal_path(&self, path: &std::path::Path) {
        let path = path.to_owned();
        let ui = self.ui.app.clone();
        // Explorer and filesystem calls can block while the window must stay responsive.
        if let Err(error) = std::thread::Builder::new()
            .name("explorer-reveal".into())
            .spawn(move || {
                if let Err(error) = platform::reveal(&path) {
                    let _ = ui.emit("state", json!({"status":error.to_string()}));
                }
            })
        {
            self.ui().set_status(
                tr_format!(
                    "无法启动资源管理器操作：{error}",
                    "Cannot start File Explorer operation: {error}",
                    "エクスプローラーの操作を開始できません：{error}"
                )
                .into(),
            );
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

    fn writes_pending(&self) -> bool {
        self.pending_saves.get() != 0 || self.output_pending.get().is_some()
    }

    fn save_preferences(self: &Rc<Self>) {
        let task = Task::SavePreferences(self.settings.borrow().clone());
        if self.tasks.send(task).is_err() {
            self.ui().set_status(
                tr!(
                    "图片处理线程已经停止",
                    "Image processing stopped",
                    "画像処理が停止しました"
                )
                .into(),
            );
            return;
        }
        self.pending_saves.set(self.pending_saves.get() + 1);
        self.poll_worker();
    }

    fn show_schedule(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        let schedule = &settings.schedule;
        let random = &settings.random_schedule;
        ui.put("random_conflict", json!(settings.random_conflict()));
        ui.put("random_lock_screen", json!(random.lock_screen));
        ui.put("random_enabled", json!(random.enabled));
        ui.put("random_minutes", json!(random.minutes));
        ui.put("random_sources", json!(random.output.include_sources));
        ui.put(
            "random_mode",
            json!(i32::from(random.output.mode == OutputMode::HardLink)),
        );
        ui.put("random_directory", json!(random.output.directory));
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
        if let Some(t) = self.ui().app.tray_by_id("tray") {
            let _ = t.set_tooltip(Some(tr_format!(
                "壁纸拼贴 · {status}",
                "Wallpaper Collage · {status}",
                "壁紙コラージュ · {status}"
            )));
        }
    }

    fn show_current_output(&self) {
        let ui = self.ui();
        let settings = self.settings.borrow();
        ui.put("sync_lock_screen", json!(settings.sync_lock_screen));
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
        self.resume_random_if_resolved();
        self.save_preferences();
    }

    fn update_schedule_interval(self: &Rc<Self>) {
        let ui = self.ui();
        let Ok(minutes @ 1..=1440) = ui.get_schedule_minutes().trim().parse::<u32>() else {
            return;
        };
        self.settings.borrow_mut().schedule.minutes = minutes;
        self.commit_schedule(false);
    }

    fn commit_schedule(self: &Rc<Self>, independent: bool) {
        if !independent {
            self.resume_random_if_resolved();
        }
        self.show_schedule();
        self.arm_schedule(independent);
        self.save_preferences();
    }

    fn resume_random_if_resolved(self: &Rc<Self>) {
        let ui = self.ui();
        if ui.values.borrow()["random_conflict"] == true
            && !self.settings.borrow().random_conflict()
        {
            ui.put("random_conflict", json!(false));
            self.arm_schedule(true);
        }
    }

    fn schedule_timer_for(&self, independent: bool) -> &Timer {
        if independent {
            &self.random_timer
        } else {
            &self.schedule_timer
        }
    }

    fn arm_schedule(self: &Rc<Self>, independent: bool) {
        self.schedule_timer_for(independent).stop();
        let settings = self.settings.borrow();
        let (enabled, ready, minutes) = settings.schedule_state(independent);
        if enabled && ready && !self.quit_pending.get() {
            self.schedule_after(independent, Duration::from_secs(u64::from(minutes) * 60));
        }
    }

    fn schedule_after(self: &Rc<Self>, independent: bool, duration: Duration) {
        let weak = Rc::downgrade(self);
        self.schedule_timer_for(independent)
            .start(TimerMode::SingleShot, duration, move || {
                if let Some(controller) = weak.upgrade() {
                    if controller.ui().get_busy() {
                        controller.schedule_after(independent, Duration::from_secs(2));
                    } else {
                        controller.run_scheduled(independent);
                    }
                }
            });
    }

    fn run_scheduled(self: &Rc<Self>, independent: bool) {
        if self.quit_pending.get() || self.ui().get_busy() {
            return;
        }
        let settings = self.settings.borrow().clone();
        let (enabled, ready, _) = settings.schedule_state(independent);
        if !enabled {
            return;
        }
        if settings.sources.is_empty() || !ready {
            self.show_schedule_result(tr!(
                "请选择图片来源及输出方式",
                "Choose an image source and output method",
                "画像ソースと出力方法を選択してください"
            ));
            self.ui().set_status(
                tr!(
                    "请选择图片来源及输出方式",
                    "Choose an image source and output method",
                    "画像ソースと出力方法を選択してください"
                )
                .into(),
            );
        } else {
            self.scheduled_in_progress.set(true);
            self.loaded.set(true);
            self.dispatch(
                Task::Scheduled {
                    independent,
                    settings,
                    seed: self.next_seed(),
                    preview: !independent && !self.hidden.get(),
                    browse: self.browse_request(self.ui().get_page()),
                },
                tr!(
                    "正在定时生成壁纸…",
                    "Generating scheduled wallpaper…",
                    "壁紙を定期生成中…"
                ),
            );
        }
        self.arm_schedule(independent);
    }

    fn arm_updates(self: &Rc<Self>) {
        if self.update_due() {
            self.start_update_check(false);
        }
        let weak = Rc::downgrade(self);
        self.update_timer
            .start(TimerMode::Repeated, Duration::from_secs(3600), move || {
                if let Some(controller) = weak.upgrade()
                    && controller.update_due()
                {
                    controller.start_update_check(false);
                }
            });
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
            ui.set_update_status(String::new());
        }
        let sender = self.update_tasks.clone();
        let spawned = std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                let _ = sender.send(update::check());
            });
        if spawned.is_err() {
            self.finish_update(
                Err(tr!(
                    "无法启动检查更新的线程",
                    "Cannot start update check",
                    "更新の確認を開始できません"
                )
                .into()),
                manual,
            );
            return;
        }
        let weak = Rc::downgrade(self);
        self.update_poll
            .start(TimerMode::Repeated, Duration::from_millis(200), move || {
                if let Some(controller) = weak.upgrade() {
                    controller.poll_update(manual);
                }
            });
    }

    fn poll_update(self: &Rc<Self>, manual: bool) {
        let result = match self.update_results.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(tr!(
                "检查更新意外中断",
                "Update check interrupted",
                "更新の確認が中断されました"
            )
            .into()),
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
        ui.put("update_checked", json!(true));
        let checked_at = now_seconds();
        self.settings.borrow_mut().last_update_check = Some(checked_at);
        let _ = self.tasks.send(Task::UpdateChecked(checked_at));
        let current = update::Version::current();
        match latest.filter(|version| *version > current) {
            Some(version) => {
                ui.set_update_available(true);
                ui.put("update_version", json!(format!("v{version}")));
                ui.set_update_status(String::new());
                if manual {
                    ui.set_status(
                        tr_format!(
                            "发现新版本 v{version}，已打开下载页面",
                            "Version {version} available. Download page opened.",
                            "新しいバージョン {version} のダウンロードページを開きました"
                        )
                        .into(),
                    );
                    self.open_release_page();
                }
            }
            None => {
                ui.set_update_available(false);
                ui.put("update_version", json!(""));
                ui.set_update_status(String::new());
                if manual {
                    ui.set_status(tr!("已是最新版本", "Up to date", "最新バージョンです").into());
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
            Ok(()) => ui.set_status(
                tr!(
                    "开机启动设置已保存",
                    "Startup settings saved",
                    "起動設定を保存しました"
                )
                .into(),
            ),
            Err(error) => {
                ui.set_startup_enabled(platform::startup_enabled());
                ui.set_status(
                    tr_format!(
                        "无法更新开机启动 · {error}",
                        "Cannot change startup settings · {error}",
                        "起動設定を変更できません · {error}"
                    )
                    .into(),
                );
            }
        }
    }

    fn hide_window(self: &Rc<Self>) {
        if self.hidden.get() {
            return;
        }

        if self.ui().tray(true).is_err() {
            return;
        }
        self.ui().save_window_placement();
        if self.ui().window().destroy().is_err() {
            let _ = self.ui().tray(false);
            return;
        }
        self.hidden.set(true);
        let weak = Rc::downgrade(self);
        self.release_timer.start(
            TimerMode::SingleShot,
            Duration::from_millis(500),
            move || {
                if let Some(controller) = weak.upgrade()
                    && controller.hidden.get()
                {
                    let ui = controller.ui();
                    ui.set_has_preview(false);
                    ui.set_preview(String::new());
                    ui.set_photos(vec![]);
                    ui.put("history_groups", json!([]));
                    ui.set_preview_images(vec![]);
                    controller.photos.borrow_mut().clear();
                    controller.history_batch_paths.borrow_mut().clear();
                    controller.history_photo_paths.borrow_mut().clear();
                    controller.preview_tiles.borrow_mut().clear();
                    controller.refresh_on_restore.set(true);
                    if !ui.get_busy() && !controller.writes_pending() {
                        let _ = controller.tasks.send(Task::Release);
                    }
                }
            },
        );
    }

    fn restore_window(self: &Rc<Self>) {
        let ui = self.ui();
        if ui.show().is_err() {
            return;
        }
        self.hidden.set(false);
        self.release_timer.stop();
        let _ = ui.tray(false);
        if !self.loaded.get() || self.refresh_on_restore.get() {
            self.browse_on_finish.set(match ui.get_screen_page() {
                1 => Some(ui.get_page()),
                4 => Some(ui.get_history_page()),
                _ => None,
            });
            if ui.get_busy() {
                self.refresh_on_restore.set(true);
            } else {
                self.refresh_on_restore.set(false);
                self.restore_preview();
                if !ui.get_busy()
                    && let Some(page) = self.browse_on_finish.take()
                {
                    self.load_page(page);
                }
            }
        }
    }

    fn restore_preview(self: &Rc<Self>) {
        if self.loaded.get() {
            self.dispatch(
                Task::Redraw,
                tr!("正在恢复预览…", "Restoring preview…", "プレビューを復元中…"),
            );
        } else if !self.settings.borrow().sources.is_empty() {
            self.scan();
        }
    }

    fn request_quit(&self) {
        self.quit_pending.set(true);
        self.schedule_timer.stop();
        self.random_timer.stop();
        let ui = self.ui();
        ui.save_window_placement();
        if ui.get_reading() {
            self.stop_reading.store(true, Ordering::Relaxed);
        }
        if !self.writes_pending() && (!ui.get_busy() || ui.get_reading()) {
            let _ = self.ui().app.exit(0);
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
            tr!(
                "正在读取图片来源…",
                "Loading sources…",
                "画像ソースを読み込み中…"
            ),
        );
    }

    fn generate(self: &Rc<Self>, source: catalog::GenerationSource) {
        self.dispatch(
            Task::Generate {
                settings: self.settings.borrow().clone(),
                seed: self.seed.get(),
                browse: self.browse_request(self.ui().get_page()),
                source,
            },
            tr!(
                "正在生成预览…",
                "Generating preview…",
                "プレビューを生成中…"
            ),
        );
    }

    fn remove_source(self: &Rc<Self>, index: i32) {
        let mut settings = self.settings.borrow_mut();
        if index < 0 || index as usize >= settings.sources.len() {
            return;
        }
        let source = settings.sources.remove(index as usize);
        settings.disabled_folders.remove(&source);
        settings.recursion_exceptions.remove(&source);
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
            settings.disabled_folders.insert(source);
        }
        drop(settings);
        self.show_sources();
        self.generate(catalog::GenerationSource::PreviewUpdate);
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
        self.generate(catalog::GenerationSource::PreviewUpdate);
    }

    fn change_options(self: &Rc<Self>, change: impl FnOnce(&mut Options)) {
        let mut settings = self.settings.borrow_mut();
        change(&mut settings.options);
        settings.options = settings.options.sanitize();
        drop(settings);
        self.show_options();
        self.generate(catalog::GenerationSource::PreviewUpdate);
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
            _ => ui.set_status(
                tr!(
                    "请输入 320–8192 × 240–8192，且不超过 4000 万像素",
                    "Enter 320–8192 × 240–8192, up to 40 megapixels",
                    "320～8192 × 240～8192、4000 万画素以内で入力してください"
                )
                .into(),
            ),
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
            _ => self.ui().set_status(
                tr!(
                    "无法应用主屏分辨率，请手动输入",
                    "Cannot use primary display resolution. Enter it manually.",
                    "メイン画面の解像度を取得できません。手動で入力してください"
                )
                .into(),
            ),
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
        self.dispatch(
            Task::Store(settings),
            tr!("正在保存设置…", "Saving settings…", "設定を保存中…"),
        );
    }

    #[cfg(windows)]
    fn pick_output_directory(&self, independent: bool, title: &str) -> Option<PathBuf> {
        let window = self.ui().window();
        let directory = rfd::FileDialog::new()
            .set_parent(&window)
            .set_title(title)
            .pick_folder()?;
        if self
            .settings
            .borrow()
            .conflicts_with(&directory, independent)
        {
            self.ui().put("output_conflict", json!(true));
            return None;
        }
        Some(directory)
    }

    #[cfg(not(windows))]
    fn pick_output_directory(&self, _: bool, _: &str) -> Option<PathBuf> {
        self.ui().set_status(
            tr!(
                "文件夹选择器仅在 Windows 上可用",
                "Folder selection requires Windows",
                "フォルダー選択は Windows 専用です"
            )
            .into(),
        );
        None
    }

    fn pick_schedule_directory(self: &Rc<Self>) {
        if let Some(directory) = self.pick_output_directory(
            false,
            tr!(
                "选择壁纸自动保存文件夹",
                "Choose wallpaper auto-save folder",
                "壁紙の自動保存先を選択"
            ),
        ) {
            self.settings.borrow_mut().schedule.directory = Some(directory);
            self.commit_schedule(false);
        }
    }

    fn pick_current_output_directory(self: &Rc<Self>, independent: bool) {
        let title = if independent {
            tr!(
                "选择额外定时随机的输出目录",
                "Choose random collage output folder",
                "ランダムコラージュの出力先を選択"
            )
        } else {
            tr!(
                "选择当前拼贴输出文件夹",
                "Choose current collage output folder",
                "現在のコラージュの出力先を選択"
            )
        };
        if let Some(directory) = self.pick_output_directory(independent, title) {
            if independent {
                self.settings.borrow_mut().random_schedule.output.directory = Some(directory);
                self.commit_schedule(true);
            } else {
                self.settings.borrow_mut().current_output.directory = Some(directory);
                self.commit_current_output();
            }
        }
    }

    #[cfg(windows)]
    fn choose_sources(self: &Rc<Self>, folder: bool) {
        let ui = self.ui();
        let dialog = rfd::FileDialog::new().set_parent(&ui.window());
        let paths = if folder {
            dialog
                .set_title(tr!(
                    "选择图片文件夹",
                    "Choose image folder",
                    "画像フォルダーを選択"
                ))
                .pick_folder()
                .into_iter()
                .collect()
        } else {
            dialog
                .set_title(tr!("选择图片", "Choose images", "画像を選択"))
                .add_filter(
                    tr!("图片", "Images", "画像"),
                    &["jpg", "jpeg", "png", "webp", "bmp"],
                )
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
            drop(settings);
            self.show_sources();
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
            .set_parent(&ui.window())
            .set_title(tr!("导出拼贴壁纸", "Export wallpaper", "壁紙を書き出す"))
            .set_file_name(tr_format!(
                "壁纸拼贴.{extension}",
                "Wallpaper Collage.{extension}",
                "壁紙コラージュ.{extension}"
            ))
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
            ui.set_status(
                tr_format!(
                    "文件名应以 .{extension} 结尾",
                    "File name must end in .{extension}",
                    "ファイル名の末尾を .{extension} にしてください"
                )
                .into(),
            );
            return;
        }
        self.dispatch(
            Task::Export(path, format),
            tr!(
                "正在合成并导出壁纸…",
                "Composing and exporting wallpaper…",
                "壁紙を合成して書き出し中…"
            ),
        );
    }

    #[cfg(not(windows))]
    fn choose_sources(self: &Rc<Self>, _folder: bool) {
        self.ui().set_status(
            tr!(
                "图片选择器仅在 Windows 上可用",
                "Image selection requires Windows",
                "画像選択は Windows 専用です"
            )
            .into(),
        );
    }

    #[cfg(not(windows))]
    fn save(self: &Rc<Self>) {
        self.ui().set_status(
            tr!(
                "导出对话框仅在 Windows 上可用",
                "Export dialog requires Windows",
                "書き出しダイアログは Windows 専用です"
            )
            .into(),
        );
    }
}
