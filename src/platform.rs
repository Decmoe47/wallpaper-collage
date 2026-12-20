use std::{io, path::Path};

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
            return Err(io::Error::other("当前程序路径过长，无法注册开机启动"));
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

    let name = wide(path);
    // Canonical filesystem paths carry the extended path prefix. The shell parser
    // uses the equivalent Win32 spelling, including UNC paths.
    let unc = wide(r"\\?\UNC\");
    let local = wide(r"\\?\");
    let name = if name.starts_with(&unc[..unc.len() - 1]) {
        [
            vec![b'\\' as u16, b'\\' as u16],
            name[unc.len() - 1..].to_vec(),
        ]
        .concat()
    } else if name.starts_with(&local[..local.len() - 1]) {
        name[local.len() - 1..].to_vec()
    } else {
        name
    };
    let directory = path.is_dir();
    let result = reveal_with_shell(&name, directory);
    if directory || result.is_ok() {
        return result;
    }
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "原图已移动或删除"));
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
        .map_err(|error| io::Error::other(format!("无法打开资源管理器：{error}")))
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
        return Err(io::Error::other(format!(
            "无法初始化资源管理器操作（0x{initialized:08X}）"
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
        Err(io::Error::other(format!("无法打开资源管理器：{error}")))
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
        return Err(io::Error::other("无法解析原图路径"));
    }
    // Zero child IDs tells Explorer to open the parent and select this item.
    let selected = unsafe { SHOpenFolderAndSelectItems(item, 0, null(), 0) };
    unsafe { CoTaskMemFree(item.cast()) };
    if selected >= 0 {
        Ok(())
    } else {
        Err(io::Error::other("无法在资源管理器中选中原图"))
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
        Err(io::Error::other(format!(
            "无法在浏览器中打开下载页面（错误 {result}）"
        )))
    }
}

#[cfg(windows)]
pub fn copy_image(path: &Path) -> io::Result<()> {
    let pixels = crate::catalog::decode_path(path)
        .map_err(io::Error::other)?
        .into_rgba8();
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
    Err(io::Error::other("仅 Windows 支持设置桌面壁纸"))
}

#[cfg(not(windows))]
pub fn startup_enabled() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_startup(_enabled: bool) -> io::Result<()> {
    Err(io::Error::other("仅 Windows 支持开机启动"))
}

#[cfg(not(windows))]
pub fn reveal(_path: &Path) -> io::Result<()> {
    Err(io::Error::other("仅 Windows 支持资源管理器定位"))
}

#[cfg(not(windows))]
pub fn copy_image(_path: &Path) -> io::Result<()> {
    Err(io::Error::other("仅 Windows 支持复制图片"))
}

#[cfg(not(windows))]
pub fn open_url(_url: &str) -> io::Result<()> {
    Err(io::Error::other("仅 Windows 支持打开下载页面"))
}
