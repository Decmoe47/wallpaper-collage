use std::{
    io,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
};

#[cfg(windows)]
fn shell_name(path: &Path) -> Vec<u16> {
    let name = wide(path);
    // Canonical filesystem paths carry the extended path prefix. The shell parser
    // uses the equivalent Win32 spelling, including UNC paths.
    let unc = wide(r"\\?\UNC\");
    let local = wide(r"\\?\");
    if name.starts_with(&unc[..unc.len() - 1]) {
        [
            vec![b'\\' as u16, b'\\' as u16],
            name[unc.len() - 1..].to_vec(),
        ]
        .concat()
    } else if name.starts_with(&local[..local.len() - 1]) {
        name[local.len() - 1..].to_vec()
    } else {
        name
    }
}

#[cfg(windows)]
pub fn apply_lock_screen(image: &image::RgbImage) -> Result<(), Box<dyn std::error::Error>> {
    use windows::{
        Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
        System::UserProfile::LockScreen,
        Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    };
    static UPDATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = UPDATE.lock().unwrap();
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95).encode_image(image)?;
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
    let result = (|| -> windows::core::Result<()> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(&bytes)?;
        stream.WriteAsync(&writer.DetachBuffer()?)?.join()?;
        stream.Seek(0)?;
        LockScreen::SetImageStreamAsync(&stream)?.join()
    })();
    unsafe { CoUninitialize() };
    Ok(result?)
}

#[cfg(not(windows))]
pub fn apply_lock_screen(_: &image::RgbImage) -> Result<(), Box<dyn std::error::Error>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
pub fn display_path(path: &Path) -> String {
    let name = shell_name(path);
    String::from_utf16_lossy(&name[..name.len() - 1])
}

#[cfg(not(windows))]
pub fn display_path(path: &Path) -> String {
    path.display().to_string()
}

#[cfg(windows)]
pub fn recycle_image(path: &Path) -> io::Result<()> {
    use windows::{
        Win32::{System::Com::*, UI::Shell::*},
        core::PCWSTR,
    };
    if !path.is_absolute() || !path.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let name = shell_name(path);
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(io::Error::other)?;
        let result = (|| -> windows::core::Result<bool> {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None)?;
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
            op.SetOperationFlags(
                FOFX_RECYCLEONDELETE
                    | FOF_WANTNUKEWARNING
                    | FOF_SILENT
                    | FOF_NOERRORUI
                    | FOF_NOCONFIRMATION,
            )?;
            op.DeleteItem(&item, None)?;
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        })();
        CoUninitialize();
        if !result.map_err(io::Error::other)? || path.try_exists()? {
            return Err(io::ErrorKind::Other.into());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn recycle_image(_: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(windows)]
pub fn release_heap_cache() {
    use windows_sys::Win32::System::{
        Memory::{GetProcessHeap, HeapOptimizeResources, HeapSetInformation},
        SystemServices::{
            HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
        },
    };
    let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
        Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
        Flags: 0,
    };
    // Rust's system allocator uses the process heap. Only discard unused blocks.
    unsafe {
        HeapSetInformation(
            GetProcessHeap(),
            HeapOptimizeResources,
            (&raw const info).cast(),
            size_of_val(&info),
        );
    }
}

#[cfg(windows)]
fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    value.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(windows)]
const STARTUP_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
#[cfg(windows)]
const STARTUP_NAME: &str = "WallpaperCollage";

#[cfg(windows)]
const STORAGE_KEY: &str = "Software\\WallpaperCollage";
#[cfg(windows)]
const STORAGE_VALUE: &str = "DataDirectory";

#[cfg(windows)]
pub fn legacy_data_directories() -> impl Iterator<Item = std::path::PathBuf> {
    let profile = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .map(|directory| {
            directory
                .join("WallpaperCollage")
                .join("data-location.json")
        });
    let exe_directory = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned));
    let sidecar = exe_directory
        .as_ref()
        .map(|directory| directory.join("WallpaperCollage-location.json"));
    profile
        .into_iter()
        .chain(sidecar)
        .filter_map(|file| read_data_location(&file))
        .chain(std::iter::once_with(registry_data_directory).flatten())
        .chain(exe_directory.map(|directory| directory.join("WallpaperCollage-data")))
}

#[cfg(windows)]
fn read_data_location(file: &Path) -> Option<std::path::PathBuf> {
    let path: std::path::PathBuf = crate::catalog::read_json(file).ok()?;
    path.is_absolute().then_some(path)
}

#[cfg(windows)]
fn registry_data_directory() -> Option<std::path::PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr::null_mut};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

    let mut value = vec![0u16; 32_768];
    let mut bytes = (value.len() * size_of::<u16>()) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(STORAGE_KEY).as_ptr(),
            wide(STORAGE_VALUE).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let end = value.iter().position(|&unit| unit == 0)?;
    let path = PathBuf::from(OsString::from_wide(&value[..end]));
    path.is_absolute().then_some(path)
}

#[cfg(windows)]
pub fn startup_enabled() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let mut size = 0;
    // Query only this app's named value under the current user's startup key.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(STARTUP_KEY).as_ptr(),
            wide(STARTUP_NAME).as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        ) == 0
    }
}

#[cfg(windows)]
pub fn set_startup(enabled: bool) -> io::Result<()> {
    use std::ffi::OsString;
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };

    let key = wide(STARTUP_KEY);
    let name = wide(STARTUP_NAME);
    let result = if enabled {
        let mut command = OsString::from("\"");
        command.push(std::env::current_exe()?);
        command.push("\" --tray");
        let value = wide(command);
        if value.len() > 260 {
            return Err(io::Error::other(tr!(
                "当前程序路径过长，无法注册开机启动",
                "App path too long for startup registration",
                "パスが長すぎるため自動起動を登録できません"
            )));
        }
        // The string includes its terminator and remains valid for the duration of the call.
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * size_of::<u16>()) as u32,
            )
        }
    } else {
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        if status == ERROR_FILE_NOT_FOUND {
            0
        } else {
            status
        }
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(result as i32))
    }
}

#[cfg(windows)]
pub fn reveal(path: &Path) -> io::Result<()> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::process::CommandExt;

    let name = shell_name(path);
    let directory = path.is_dir();
    let result = reveal_with_shell(&name, directory);
    if directory || result.is_ok() {
        return result;
    }
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            tr!(
                "原图已移动或删除",
                "Original moved or deleted",
                "元画像は移動または削除されました"
            ),
        ));
    }
    // Explorer quotes the path after the comma. No command interpreter is involved.
    let mut argument = OsString::from("/select,\"");
    argument.push(OsString::from_wide(&name[..name.len() - 1]));
    argument.push("\"");
    let explorer = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("explorer.exe");
    std::process::Command::new(explorer)
        .raw_arg(argument)
        .spawn()
        .map(|_| ())
        .map_err(|error| {
            io::Error::other(tr_format!(
                "无法打开资源管理器：{error}",
                "Cannot open File Explorer: {error}",
                "エクスプローラーを開けません：{error}"
            ))
        })
}

#[cfg(windows)]
fn reveal_with_shell(name: &[u16], directory: bool) -> io::Result<()> {
    use std::ptr::null;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };

    let initialized = unsafe {
        CoInitializeEx(
            null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    if initialized < 0 {
        return Err(io::Error::other(tr_format!(
            "无法初始化资源管理器操作（0x{initialized:08X}）",
            "Cannot initialize File Explorer (0x{initialized:08X})",
            "エクスプローラーを初期化できません（0x{initialized:08X}）"
        )));
    }
    let result = if directory {
        open_explorer_directory(name)
    } else {
        select_explorer_file(name)
    };
    unsafe { CoUninitialize() };
    result
}

#[cfg(windows)]
fn open_explorer_directory(name: &[u16]) -> io::Result<()> {
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb = wide("explore");
    let mut operation = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // The worker has no message loop to finish an asynchronous launch.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: name.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut operation) } != 0 {
        Ok(())
    } else {
        let error = io::Error::last_os_error();
        Err(io::Error::other(tr_format!(
            "无法打开资源管理器：{error}",
            "Cannot open File Explorer: {error}",
            "エクスプローラーを開けません：{error}"
        )))
    }
}

#[cfg(windows)]
fn select_explorer_file(name: &[u16]) -> io::Result<()> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName};

    let mut item = null_mut();
    let parsed = unsafe { SHParseDisplayName(name.as_ptr(), null_mut(), &mut item, 0, null_mut()) };
    if parsed < 0 || item.is_null() {
        return Err(io::Error::other(tr!(
            "无法解析原图路径",
            "Cannot resolve original path",
            "元画像のパスを解決できません"
        )));
    }
    // Zero child IDs tells Explorer to open the parent and select this item.
    let selected = unsafe { SHOpenFolderAndSelectItems(item, 0, null(), 0) };
    unsafe { CoTaskMemFree(item.cast()) };
    if selected >= 0 {
        Ok(())
    } else {
        Err(io::Error::other(tr!(
            "无法在资源管理器中选中原图",
            "Cannot select original in File Explorer",
            "エクスプローラーで元画像を選択できません"
        )))
    }
}

#[cfg(windows)]
fn shell_execute(operation: &str, target: &[u16]) -> isize {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let operation = wide(operation);
    // Values above SE_ERR_* (32) are shell handles; below means the launch failed.
    (unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    }) as isize
}

#[cfg(windows)]
pub fn open_url(url: &str) -> io::Result<()> {
    let result = shell_execute("open", &wide(url));
    if result > 32 {
        Ok(())
    } else {
        Err(io::Error::other(tr_format!(
            "无法在浏览器中打开下载页面（错误 {result}）",
            "Cannot open download page in browser (error {result})",
            "ブラウザーでダウンロードページを開けません（エラー {result}）"
        )))
    }
}

#[cfg(windows)]
fn clipboard_png_size(pixels: &image::RgbaImage) -> io::Result<usize> {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    // Mirror arboard's Windows PNG encoder without retaining the encoded image.
    let mut size = 0usize;
    struct Counter<'a>(&'a mut usize);
    impl io::Write for Counter<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            *self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    PngEncoder::new(Counter(&mut size))
        .write_image(
            pixels,
            pixels.width(),
            pixels.height(),
            ExtendedColorType::Rgba8,
        )
        .map_err(io::Error::other)?;
    Ok(size)
}

#[cfg(windows)]
fn fit_clipboard_image(source: image::RgbaImage, limit: usize) -> io::Result<image::RgbaImage> {
    use image::imageops::{FilterType, resize};
    let original = clipboard_png_size(&source)?;
    if original <= limit {
        return Ok(source);
    }
    // Leave 0.5–1 MB of headroom. At the 1 MB setting aim for 0.5 MB.
    let upper = limit - 500_000;
    let lower = limit.saturating_sub(1_000_000).max(450_000);
    let target = (lower + upper) / 2;
    let (w, h) = source.dimensions();
    let edge = w.max(h);
    let (mut low, mut high) = (0, edge);
    let mut best = None;
    let mut best_size = 0;
    // Estimate by area, then search whole-pixel dimensions using measured PNG sizes.
    let mut next = (edge as f64 * (target as f64 / original as f64).sqrt()) as u32;
    while high - low > 1 {
        let n = next.clamp(low + 1, high - 1);
        let scale = |v| ((v as f64 * n as f64 / edge as f64).round() as u32).max(1);
        let candidate = resize(&source, scale(w), scale(h), FilterType::Triangle);
        let size = clipboard_png_size(&candidate)?;
        if size <= upper {
            low = n;
            if size > best_size {
                best_size = size;
                best = Some(candidate);
            }
            if size >= lower {
                break;
            }
        } else {
            high = n;
        }
        next = low + (high - low) / 2;
    }
    best.ok_or_else(|| io::Error::other("PNG exceeds size limit"))
}

#[cfg(all(test, windows))]
#[test]
fn copy_limit_preserves_small_images_and_fits_large_ones() {
    let small = image::RgbaImage::from_pixel(120, 80, image::Rgba([20, 40, 60, 80]));
    let exact = clipboard_png_size(&small).unwrap();
    assert_eq!(fit_clipboard_image(small.clone(), exact).unwrap(), small);

    let mut seed = 12345u32;
    let large = image::RgbaImage::from_fn(800, 1200, |_, _| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        image::Rgba([seed as u8, (seed >> 8) as u8, (seed >> 16) as u8, 255])
    });
    for (limit, range) in [
        (1_000_000, 450_000..=500_000),
        (2_000_000, 1_000_000..=1_500_000),
        (3_000_000, 2_000_000..=2_500_000),
    ] {
        let fitted = fit_clipboard_image(large.clone(), limit).unwrap();
        let size = clipboard_png_size(&fitted).unwrap();
        println!("limit={limit}, png={size}");
        assert!(range.contains(&size));
        assert!((fitted.width() * 3).abs_diff(fitted.height() * 2) <= 2);
    }
}

#[cfg(windows)]
pub fn copy_image(path: &Path, limit_mb: Option<u32>) -> io::Result<()> {
    let mut pixels = crate::catalog::decode_path(path)
        .map_err(io::Error::other)?
        .into_rgba8();
    if let Some(mb) = limit_mb {
        pixels = fit_clipboard_image(pixels, mb.clamp(1, 1024) as usize * 1_000_000)?;
    }
    let image = arboard::ImageData {
        width: pixels.width() as usize,
        height: pixels.height() as usize,
        bytes: pixels.as_raw().as_slice().into(),
    };
    arboard::Clipboard::new()
        .and_then(|mut clipboard| clipboard.set_image(image))
        .map_err(io::Error::other)
}

#[cfg(windows)]
pub fn instance_lock(data: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::create_dir_all(data)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(data.join("instance.lock"))
}

pub struct Hotkey {
    commands: Sender<HotkeyCommand>,
}

enum HotkeyCommand {
    Set(String, Sender<Result<(), String>>),
    Suspend(Sender<()>),
    Resume(Sender<Result<(), String>>),
}

pub enum HotkeyEvent {
    Triggered,
    RegistrationFailed(String),
}

impl Hotkey {
    pub fn start(initial: String) -> (Self, Receiver<HotkeyEvent>) {
        let (commands, command_rx) = mpsc::channel::<HotkeyCommand>();
        let (trigger_tx, trigger_rx) = mpsc::channel();
        std::thread::spawn(move || {
            #[cfg(windows)]
            initialize_hotkey_message_queue();
            let initial_result = register_initial(&initial);
            let mut current = initial_result.as_ref().ok().map(|_| initial);
            if let Err(error) = initial_result {
                let _ = trigger_tx.send(HotkeyEvent::RegistrationFailed(tr_format!(
                    "启动快捷键注册失败：{error}",
                    "Cannot register shortcut at startup: {error}",
                    "起動時にショートカットを登録できません：{error}"
                )));
            }
            let mut suspended = false;
            loop {
                while let Ok(command) = command_rx.try_recv() {
                    match command {
                        HotkeyCommand::Set(value, reply) => {
                            let previous = current.clone();
                            #[cfg(windows)]
                            if previous.is_some() && !suspended {
                                unregister_hotkey();
                            }
                            match register_initial(&value) {
                                Ok(()) => {
                                    current = Some(value);
                                    suspended = false;
                                    let _ = reply.send(Ok(()));
                                }
                                Err(error) => {
                                    let restore_error = previous
                                        .as_deref()
                                        .and_then(|old| register_initial(old).err());
                                    current = if restore_error.is_none() {
                                        previous
                                    } else {
                                        None
                                    };
                                    suspended = false;
                                    let message = match restore_error {
                                        Some(restore_error) => tr_format!(
                                            "{error}；恢复原快捷键也失败：{restore_error}",
                                            "{error}. Cannot restore previous shortcut: {restore_error}",
                                            "{error}。以前のショートカットも復元できません：{restore_error}"
                                        ),
                                        None => error.to_string(),
                                    };
                                    let _ = reply.send(Err(message));
                                }
                            }
                        }
                        HotkeyCommand::Suspend(reply) => {
                            #[cfg(windows)]
                            if current.is_some() && !suspended {
                                unregister_hotkey();
                            }
                            suspended = true;
                            let _ = reply.send(());
                        }
                        HotkeyCommand::Resume(reply) => {
                            if suspended {
                                let result =
                                    current.as_deref().map(register_initial).unwrap_or(Ok(()));
                                suspended = result.is_err();
                                if let Err(error) = result {
                                    let message = tr_format!(
                                        "恢复快捷键失败：{error}",
                                        "Shortcut restore failed: {error}",
                                        "ショートカットの復元に失敗しました：{error}"
                                    );
                                    let _ = trigger_tx
                                        .send(HotkeyEvent::RegistrationFailed(message.clone()));
                                    let _ = reply.send(Err(message));
                                } else {
                                    let _ = reply.send(Ok(()));
                                }
                            } else {
                                let _ = reply.send(Ok(()));
                            }
                        }
                    }
                }
                if !suspended {
                    #[cfg(windows)]
                    pump_hotkey(&trigger_tx);
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
        });
        (Self { commands }, trigger_rx)
    }

    pub fn set(&self, value: String) -> Result<(), String> {
        let (reply, result) = mpsc::channel();
        self.commands
            .send(HotkeyCommand::Set(value, reply))
            .map_err(|_| {
                tr!(
                    "快捷键线程已停止",
                    "Shortcut thread stopped",
                    "ショートカットの処理が停止しました"
                )
                .to_owned()
            })?;
        result.recv().map_err(|_| {
            tr!(
                "快捷键线程已停止",
                "Shortcut thread stopped",
                "ショートカットの処理が停止しました"
            )
            .to_owned()
        })?
    }

    pub fn suspend(&self) -> Result<(), String> {
        let (reply, result) = mpsc::channel();
        self.commands
            .send(HotkeyCommand::Suspend(reply))
            .map_err(|_| {
                tr!(
                    "快捷键线程已停止",
                    "Shortcut thread stopped",
                    "ショートカットの処理が停止しました"
                )
                .to_owned()
            })?;
        result.recv().map_err(|_| {
            tr!(
                "快捷键线程已停止",
                "Shortcut thread stopped",
                "ショートカットの処理が停止しました"
            )
            .to_owned()
        })
    }

    pub fn resume(&self) -> Result<(), String> {
        let (reply, result) = mpsc::channel();
        self.commands
            .send(HotkeyCommand::Resume(reply))
            .map_err(|_| {
                tr!(
                    "快捷键线程已停止",
                    "Shortcut thread stopped",
                    "ショートカットの処理が停止しました"
                )
                .to_owned()
            })?;
        result.recv().map_err(|_| {
            tr!(
                "快捷键线程已停止",
                "Shortcut thread stopped",
                "ショートカットの処理が停止しました"
            )
            .to_owned()
        })?
    }
}

#[cfg(windows)]
const HOTKEY_ID: i32 = 0x5743;

fn register_initial(initial: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        register_hotkey(initial)
    }
    #[cfg(not(windows))]
    {
        let _ = initial;
        Ok(())
    }
}

#[cfg(windows)]
fn unregister_hotkey() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
    unsafe {
        UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
    }
}

#[cfg(windows)]
fn initialize_hotkey_message_queue() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};
    let mut message = MSG::default();
    unsafe {
        PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
    }
}

#[cfg(windows)]
fn pump_hotkey(trigger: &Sender<HotkeyEvent>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        if message.message == WM_HOTKEY {
            let _ = trigger.send(HotkeyEvent::Triggered);
        }
    }
}

#[cfg(windows)]
fn register_hotkey(value: &str) -> io::Result<()> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey;
    let (modifiers, key) = parse_hotkey(value).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            tr!(
                "快捷键格式无效",
                "Invalid shortcut format",
                "ショートカットの形式が無効です"
            ),
        )
    })?;
    let registered = unsafe { RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, modifiers, key) };
    if registered != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn parse_hotkey(value: &str) -> Option<(u32, u32)> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let mut modifiers = 0;
    let mut key = None;
    for part in value
        .split('+')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        match part.to_ascii_uppercase().as_str() {
            "CTRL" | "CONTROL" => modifiers |= 0x0002,
            "ALT" => modifiers |= 0x0001,
            "SHIFT" => modifiers |= 0x0004,
            "WIN" | "WINDOWS" => modifiers |= 0x0008,
            "`" => key = Some(u32::from(VK_OEM_3)),
            "-" => key = Some(u32::from(VK_OEM_MINUS)),
            "=" => key = Some(u32::from(VK_OEM_PLUS)),
            "[" => key = Some(u32::from(VK_OEM_4)),
            "]" => key = Some(u32::from(VK_OEM_6)),
            "\\" => key = Some(u32::from(VK_OEM_5)),
            ";" => key = Some(u32::from(VK_OEM_1)),
            "'" => key = Some(u32::from(VK_OEM_7)),
            "," => key = Some(u32::from(VK_OEM_COMMA)),
            "." => key = Some(u32::from(VK_OEM_PERIOD)),
            "/" => key = Some(u32::from(VK_OEM_2)),
            "INTLBACKSLASH" => key = Some(u32::from(VK_OEM_102)),
            "HOME" => key = Some(u32::from(VK_HOME)),
            "END" => key = Some(u32::from(VK_END)),
            "PGUP" => key = Some(u32::from(VK_PRIOR)),
            "PGDN" => key = Some(u32::from(VK_NEXT)),
            "PAUSE" => key = Some(u32::from(VK_PAUSE)),
            "SCRLK" => key = Some(u32::from(VK_SCROLL)),
            value if value.len() == 1 && value.as_bytes()[0].is_ascii_alphanumeric() => {
                key = Some(u32::from(value.as_bytes()[0]));
            }
            value if value.starts_with('F') => {
                let number = value[1..].parse::<u32>().ok()?;
                if (1..=12).contains(&number) {
                    key = Some(0x70 + number - 1);
                }
            }
            _ => return None,
        }
    }
    // Windows reports Ctrl+Pause as Break.
    let key = match key? {
        k if k == u32::from(VK_PAUSE) && modifiers & MOD_CONTROL != 0 => u32::from(VK_CANCEL),
        k => k,
    };
    let standalone = matches!(
        key as u16,
        VK_F1..=VK_F12 | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_PAUSE | VK_SCROLL
    );
    (modifiers != 0 || standalone).then_some((modifiers, key))
}

#[cfg(all(test, windows))]
mod hotkey_tests {
    use super::parse_hotkey;

    #[test]
    fn parses_special_hotkeys() {
        for (name, vk) in [
            (";", 0xba),
            ("=", 0xbb),
            (",", 0xbc),
            ("-", 0xbd),
            (".", 0xbe),
            ("/", 0xbf),
            ("`", 0xc0),
            ("[", 0xdb),
            ("\\", 0xdc),
            ("]", 0xdd),
            ("'", 0xde),
            ("IntlBackslash", 0xe2),
            ("Home", 0x24),
            ("End", 0x23),
            ("PgUp", 0x21),
            ("PgDn", 0x22),
            ("Pause", 0x03),
            ("ScrLk", 0x91),
        ] {
            assert_eq!(parse_hotkey(&format!("Ctrl+{name}")), Some((2, vk)));
            assert_eq!(parse_hotkey(&format!("Ctrl+Shift+{name}")), Some((6, vk)));
            let standalone = match name {
                "Pause" => Some((0, 0x13)),
                "Home" | "End" | "PgUp" | "PgDn" | "ScrLk" => Some((0, vk)),
                _ => None,
            };
            assert_eq!(parse_hotkey(name), standalone);
        }
        assert_eq!(parse_hotkey("Alt+Pause"), Some((1, 0x13)));
    }

    #[test]
    fn parses_default_and_custom_function_keys() {
        assert_eq!(
            parse_hotkey("Ctrl+Shift+W"),
            Some((0x0002 | 0x0004, b'W' as u32))
        );
        for number in 1..=12 {
            assert_eq!(
                parse_hotkey(&format!("F{number}")),
                Some((0, 0x70 + number - 1))
            );
        }
        assert_eq!(parse_hotkey("F1"), Some((0, 0x70)));
        assert_eq!(parse_hotkey("A"), None);
    }
}

#[cfg(windows)]
pub fn primary_resolution() -> Option<(u32, u32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
    };

    let mut mode = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // A null device name selects the default display. The structure stores pixels at native DPI.
    (unsafe { EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut mode) } != 0)
        .then_some((mode.dmPelsWidth, mode.dmPelsHeight))
}

#[cfg(windows)]
pub fn apply_wallpaper(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SPIF_UPDATEINIFILE, SystemParametersInfoW,
    };

    let mut name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // The native call reads a null-terminated UTF-16 path for the duration of the call.
    let result = unsafe {
        SystemParametersInfoW(
            SPI_SETDESKWALLPAPER,
            0,
            name.as_mut_ptr().cast(),
            SPIF_UPDATEINIFILE | SPIF_SENDCHANGE,
        )
    };
    if result != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(windows))]
pub fn primary_resolution() -> Option<(u32, u32)> {
    None
}

#[cfg(not(windows))]
pub fn apply_wallpaper(_path: &Path) -> io::Result<()> {
    Err(io::Error::other(tr!(
        "仅 Windows 支持设置桌面壁纸",
        "Setting wallpaper requires Windows",
        "壁紙設定は Windows 専用です"
    )))
}

#[cfg(not(windows))]
pub fn startup_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_startup(_enabled: bool) -> io::Result<()> {
    Err(io::Error::other(tr!(
        "仅 Windows 支持开机启动",
        "Automatic startup requires Windows",
        "自動起動は Windows 専用です"
    )))
}

#[cfg(not(windows))]
pub fn reveal(_path: &Path) -> io::Result<()> {
    Err(io::Error::other(tr!(
        "仅 Windows 支持资源管理器定位",
        "Locating files requires Windows",
        "ファイルの場所の表示は Windows 専用です"
    )))
}

#[cfg(not(windows))]
pub fn copy_image(_path: &Path, _limit_mb: Option<u32>) -> io::Result<()> {
    Err(io::Error::other(tr!(
        "仅 Windows 支持复制图片",
        "Copying images requires Windows",
        "画像コピーは Windows 専用です"
    )))
}

#[cfg(not(windows))]
pub fn open_url(_url: &str) -> io::Result<()> {
    Err(io::Error::other(tr!(
        "仅 Windows 支持打开下载页面",
        "Opening downloads requires Windows",
        "ダウンロードページの表示は Windows 専用です"
    )))
}
