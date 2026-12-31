use crate::{
    catalog,
    render::{self, Format},
};
use image::RgbImage;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(default)]
pub struct CurrentOutput {
    pub directory: Option<PathBuf>,
    pub include_sources: bool,
    pub mode: OutputMode,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    Copy,
    #[default]
    HardLink,
}

// Retain the ownership record from settings that only supported hard links.
const RECORD: &str = "current-links.json";
const WALLPAPER: &str = "current-wallpaper";
type OutputResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Deserialize, Serialize)]
struct OutputFile {
    path: PathBuf,
    id: FileId,
}

impl OutputFile {
    fn remove(&self) -> io::Result<()> {
        let parent = self.path.parent().expect("output has a parent directory");
        // If an output directory was replaced by a junction, leave its new contents alone.
        if missing(parent.canonicalize())?.as_deref() == Some(parent) {
            missing(remove_owned_file(&self.path, self.id))?;
        }
        Ok(())
    }
}

fn missing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn read_record(data: &Path) -> io::Result<Vec<OutputFile>> {
    Ok(missing(catalog::read_json(&data.join(RECORD)))?.unwrap_or_default())
}

pub fn paths(data: &Path) -> Vec<PathBuf> {
    read_record(data)
        .unwrap_or_default()
        .into_iter()
        .map(|file| file.path)
        .collect()
}

pub fn has_files(data: &Path) -> bool {
    data.join(RECORD).exists() || data.join(WALLPAPER).exists()
}

// The output worker can be creating these names while the catalog is scanning.
pub fn generated_parent(path: &Path) -> Option<&Path> {
    let name = path.file_stem()?.to_str()?;
    let parent = path.parent()?;
    if name == "wallpaper-collage-current" {
        return Some(parent);
    }
    let index = name.strip_prefix("wallpaper-collage-")?;
    if index.len() == 2
        && index.bytes().all(|byte| byte.is_ascii_digit())
        && parent.file_name()?.eq_ignore_ascii_case("sources")
    {
        return parent.parent();
    }
    None
}

pub fn clear(data: &Path) -> io::Result<()> {
    for file in read_record(data)? {
        file.remove()?;
    }
    missing(fs::remove_file(data.join(RECORD)))?;
    missing(fs::remove_file(data.join(WALLPAPER)))?;
    Ok(())
}

pub fn publish(
    data: &Path,
    directory: &Path,
    canvas: &RgbImage,
    format: Format,
    mode: OutputMode,
    independent: bool,
    sources: impl Iterator<Item = impl AsRef<Path>>,
) -> OutputResult {
    fs::create_dir_all(data)?;
    let record = data.join(RECORD);
    let mut files = Vec::new();
    let backing_file = data.join(WALLPAPER);
    let content = match mode {
        OutputMode::Copy => Content::Wallpaper(canvas, format),
        OutputMode::HardLink => {
            render::save(canvas, &backing_file, format)?;
            Content::HardLink(&backing_file)
        }
    };
    let prefix = if independent {
        "wallpaper-collage-random"
    } else {
        "wallpaper-collage"
    };
    let path = directory.join(format!("{prefix}-current.{}", format.extension()));
    if let Err(error) = install(&record, &mut files, path, content) {
        for file in files {
            file.remove()?;
        }
        clear(data)?;
        return Err(error);
    }

    let mut sources = sources.peekable();
    if sources.peek().is_none() {
        return Ok(());
    }
    let sources_directory = directory.join("sources");
    fs::create_dir_all(&sources_directory)?;
    let sources_directory = sources_directory.canonicalize()?;
    if sources_directory.parent() != Some(directory)
        || !sources_directory
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("sources"))
    {
        return Err(io::Error::other(tr!(
            "sources 必须是目标文件夹内的实际目录",
            "sources must be a real folder inside the destination",
            "sources は出力先の実フォルダーである必要があります"
        ))
        .into());
    }
    for (index, source) in sources.enumerate() {
        let source = source.as_ref();
        let mut name = PathBuf::from(format!("{prefix}-{:02}", index + 1));
        if let Some(extension) = source.extension() {
            name.set_extension(extension);
        }
        let content = match mode {
            OutputMode::Copy => Content::Copy(source),
            OutputMode::HardLink => Content::HardLink(source),
        };
        if let Err(error) = install(&record, &mut files, sources_directory.join(name), content) {
            for file in &files[1..] {
                file.remove()?;
            }
            files.truncate(1);
            catalog::write_json(&record, &files)?;
            return Err(error);
        }
    }
    Ok(())
}

enum Content<'a> {
    HardLink(&'a Path),
    Copy(&'a Path),
    Wallpaper(&'a RgbImage, Format),
}

fn install(
    record: &Path,
    files: &mut Vec<OutputFile>,
    path: PathBuf,
    content: Content<'_>,
) -> OutputResult {
    if missing(path.symlink_metadata())?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            tr_format!(
                "{} 已存在",
                "{} already exists",
                "{} は既に存在します",
                path.display()
            ),
        )
        .into());
    }
    if let Content::HardLink(original) = content {
        let id = FileId::read(&open_file(original)?)?;
        files.push(OutputFile {
            path: path.clone(),
            id,
        });
        catalog::write_json(record, files)?;
        return Ok(hard_link(original, &path)?);
    }

    // Reserve the filename without replacing anything, and journal it before writing image data.
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let id = match FileId::read(&file) {
        Ok(id) => id,
        Err(error) => {
            drop(file);
            fs::remove_file(&path)?;
            return Err(error.into());
        }
    };
    files.push(OutputFile { path, id });
    catalog::write_json(record, files)?;
    let mut writer = BufWriter::new(file);
    match content {
        Content::Copy(original) => {
            io::copy(&mut fs::File::open(original)?, &mut writer)?;
        }
        Content::Wallpaper(canvas, format) => render::encode(canvas, &mut writer, format)?,
        Content::HardLink(_) => unreachable!(),
    }
    Ok(writer.flush()?)
}

fn hard_link(original: &Path, path: &Path) -> io::Result<()> {
    fs::hard_link(original, path).map_err(|error| {
        let reason = if error.kind() == io::ErrorKind::CrossesDevices {
            tr!(
                "原文件和链接须位于同一卷",
                "Hard links require the same volume",
                "ハードリンクは同じボリュームに作成してください"
            )
            .into()
        } else {
            error.to_string()
        };
        io::Error::other(format!(
            "{reason}（{} → {}）",
            original.display(),
            path.display()
        ))
    })
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
struct FileId(u64, u128);

#[cfg(windows)]
impl FileId {
    fn read(file: &fs::File) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        };
        let mut info = FILE_ID_INFO::default();
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok != 0 {
            return Ok(Self(
                info.VolumeSerialNumber,
                u128::from_le_bytes(info.FileId.Identifier),
            ));
        }

        // Some volumes that can store ordinary copies use the older file ID API.
        let error = io::Error::last_os_error();
        if !unsupported_file_information(&error) {
            return Err(error);
        }
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
        let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
            | u64::from(info.ftCreationTime.dwLowDateTime);
        Ok(Self(
            u64::from(info.dwVolumeSerialNumber),
            (u128::from(created) << 64) | u128::from(index),
        ))
    }
}

#[cfg(windows)]
fn unsupported_file_information(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    error.raw_os_error().is_some_and(|code| {
        matches!(
            code as u32,
            ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED
        )
    })
}

#[cfg(windows)]
fn open_file(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

#[cfg(windows)]
fn remove_owned_file(path: &Path, id: FileId) -> io::Result<()> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FileDispositionInfo,
        FileDispositionInfoEx, SetFileInformationByHandle,
    };
    if !path.symlink_metadata()?.is_file() || FileId::read(&open_file(path)?)? != id {
        return Ok(());
    }
    let file = fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if FileId::read(&file)? != id {
        return Ok(());
    }
    // Removing a link to a read-only original must preserve the original's attributes.
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&disposition as *const FILE_DISPOSITION_INFO_EX).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    };
    if ok != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if !unsupported_file_information(&error) {
        return Err(error);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
impl FileId {
    fn read(file: &fs::File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let info = file.metadata()?;
        Ok(Self(info.dev(), u128::from(info.ino())))
    }
}

#[cfg(not(windows))]
fn open_file(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

#[cfg(not(windows))]
fn remove_owned_file(path: &Path, id: FileId) -> io::Result<()> {
    if path.symlink_metadata()?.is_file() && FileId::read(&open_file(path)?)? == id {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        render::Options,
        worker::{self, Event, Schedule, Settings, Task},
    };
    use image::Rgb;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn identity(path: &Path) -> FileId {
        FileId::read(&open_file(path).unwrap()).unwrap()
    }

    fn output_finished(event: Event, expected: u64) {
        match event {
            Event::OutputFinished { id, error } if id == expected => {
                assert!(error.is_none(), "{error:?}")
            }
            _ => panic!("expected the output completion after the foreground event"),
        }
    }

    fn output_pending(event: Event) -> u64 {
        let Event::OutputPending(id) = event else {
            panic!("expected a pending output")
        };
        id
    }

    #[test]
    fn legacy_settings_keep_their_hard_link_output() {
        let settings: Settings = serde_json::from_str(
            r#"{"current_links":{"directory":"target","include_sources":true}}"#,
        )
        .unwrap();
        assert!(settings.current_output.mode == OutputMode::HardLink);
        assert!(settings.current_output.include_sources);
        assert_eq!(
            settings.current_output.directory.as_deref(),
            Some(Path::new("target"))
        );
    }

    #[test]
    fn worker_replaces_current_output_when_switching_modes_and_restarting() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp =
            std::env::temp_dir().join(format!("wallpaper-links-{}-{unique}", std::process::id()));
        let library = temp.join("library");
        let output = library.join("links");
        let sources = output.join("sources");
        let other = temp.join("other");
        let history = temp.join("scheduled");
        let data = temp.join("data");
        for directory in [&sources, &other, &history, &library.join("nested")] {
            fs::create_dir_all(directory).unwrap();
        }
        let first = library.join("picture.png");
        let second = library.join("nested/picture.png");
        RgbImage::from_pixel(480, 270, Rgb([200, 120, 40]))
            .save(&first)
            .unwrap();
        RgbImage::from_pixel(90, 130, Rgb([30, 170, 220]))
            .save(&second)
            .unwrap();
        let original_permissions = fs::metadata(&second).unwrap().permissions();
        #[cfg(windows)]
        {
            let mut readonly = original_permissions.clone();
            readonly.set_readonly(true);
            fs::set_permissions(&second, readonly).unwrap();
        }
        let unrelated = sources.join("keep.txt");
        fs::write(&unrelated, "keep").unwrap();
        let mut settings = Settings {
            sources: vec![library],
            options: Options {
                width: 480,
                height: 270,
                minimum_count: 2,
                maximum_count: 2,
                ..Options::default()
            },
            ..Settings::default()
        };
        let (tasks, events, _) = worker::start(data.clone(), settings.clone());
        let receive = || loop {
            let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };
        tasks
            .send(Task::Scan {
                settings: settings.clone(),
                seed: 1,
                browse: None,
            })
            .unwrap();
        assert!(matches!(receive(), Event::Library { total: 2, .. }));
        assert!(matches!(receive(), Event::Preview { count: 2, .. }));

        settings.current_output = CurrentOutput {
            directory: Some(output.clone()),
            include_sources: true,
            mode: OutputMode::HardLink,
        };
        tasks.send(Task::Store(settings.clone())).unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { .. }));
        assert!(matches!(receive(), Event::Finished(status) if status == "设置已保存"));
        output_finished(receive(), id);
        let png = output.join("wallpaper-collage-current.png");
        let link_one = sources.join("wallpaper-collage-01.png");
        let link_two = sources.join("wallpaper-collage-02.png");
        assert!(identity(&png) == identity(&data.join(WALLPAPER)));
        assert_eq!(image::image_dimensions(&png).unwrap(), (480, 270));
        for original in [&first, &second] {
            assert!(
                [&link_one, &link_two]
                    .iter()
                    .any(|link| identity(link) == identity(original))
            );
        }

        settings.options.single_probability = 100;
        settings.excluded.insert(second.canonicalize().unwrap());
        tasks
            .send(Task::Generate {
                settings: settings.clone(),
                seed: 2,
                browse: None,
                source: crate::catalog::GenerationSource::PreviewUpdate,
            })
            .unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { total: 2, .. }));
        assert!(
            matches!(receive(), Event::Preview { count: 1, status, .. } if status == "预览已更新")
        );
        output_finished(receive(), id);
        assert!(identity(&link_one) == identity(&first));
        assert!(!link_two.exists());
        #[cfg(windows)]
        assert!(fs::metadata(&second).unwrap().permissions().readonly());

        settings.format = Format::Jpeg;
        settings.schedule = Schedule {
            enabled: true,
            apply: false,
            directory: Some(history),
            ..Schedule::default()
        };
        settings.options.single_probability = 0;
        settings.excluded.clear();
        tasks
            .send(Task::Scheduled {
                independent: false,
                settings: settings.clone(),
                seed: 3,
                preview: false,
                browse: None,
            })
            .unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Scheduled(status) if status == "已自动保存"));
        output_finished(receive(), id);
        assert!(!png.exists());
        let jpeg = output.join("wallpaper-collage-current.jpg");
        assert!(identity(&jpeg) == identity(&data.join(WALLPAPER)));
        assert!(link_two.exists());

        // A file put in place of an old link belongs to the user, even under the same name.
        read_record(&data)
            .unwrap()
            .into_iter()
            .find(|link| link.path == link_two.canonicalize().unwrap())
            .unwrap()
            .remove()
            .unwrap();
        fs::write(&link_two, "user file").unwrap();
        drop(tasks);
        let (tasks, events, _) = worker::start(data.clone(), settings.clone());
        settings.current_output.directory = Some(other.clone());
        tasks
            .send(Task::Scan {
                settings: settings.clone(),
                seed: 4,
                browse: None,
            })
            .unwrap();
        let receive = || loop {
            let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { total: 2, .. }));
        assert!(matches!(receive(), Event::Preview { count: 2, .. }));
        output_finished(receive(), id);
        assert!(!link_one.exists());
        assert!(!jpeg.exists());
        assert_eq!(fs::read_to_string(&link_two).unwrap(), "user file");
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "keep");
        let current = other.join("wallpaper-collage-current.jpg");
        assert!(identity(&current) == identity(&data.join(WALLPAPER)));

        let linked_wallpaper = identity(&current);
        settings.current_output.mode = OutputMode::Copy;
        tasks.send(Task::SavePreferences(settings.clone())).unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::PreferencesSaved(Ok(()))));
        output_finished(receive(), id);
        assert!(!data.join(WALLPAPER).exists());
        assert!(identity(&current) != linked_wallpaper);
        assert_eq!(image::image_dimensions(&current).unwrap(), (480, 270));
        let copies = [
            other.join("sources/wallpaper-collage-01.png"),
            other.join("sources/wallpaper-collage-02.png"),
        ];
        for original in [&first, &second] {
            let copy = copies
                .iter()
                .find(|copy| fs::read(copy).unwrap() == fs::read(original).unwrap())
                .unwrap();
            assert!(identity(copy) != identity(original));
        }

        drop(tasks);
        let mut settings: Settings = catalog::read_json(&data.join("settings.json")).unwrap();
        assert!(settings.current_output.mode == OutputMode::Copy);
        settings.options.single_probability = 100;
        settings.excluded.insert(second.canonicalize().unwrap());
        let previous_copy = identity(&current);
        let (tasks, events, _) = worker::start(data.clone(), settings.clone());
        tasks
            .send(Task::Scan {
                settings: settings.clone(),
                seed: 5,
                browse: None,
            })
            .unwrap();
        let receive = || loop {
            let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
            if !matches!(event, Event::Progress(_)) {
                break event;
            }
        };
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { total: 2, .. }));
        let Event::Preview {
            count: 1, status, ..
        } = receive()
        else {
            panic!("startup should generate a preview using only the remaining source");
        };
        assert!(
            status.starts_with("预览已更新") && !status.contains("失败"),
            "{status}"
        );
        output_finished(receive(), id);
        assert!(identity(&current) != previous_copy);
        assert_eq!(fs::read(&copies[0]).unwrap(), fs::read(&first).unwrap());
        assert!(!copies[1].exists());

        settings.current_output.include_sources = false;
        tasks.send(Task::Store(settings.clone())).unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { .. }));
        assert!(matches!(receive(), Event::Finished(status) if status == "设置已保存"));
        output_finished(receive(), id);
        assert!(current.exists());
        assert_eq!(fs::read_dir(other.join("sources")).unwrap().count(), 0);
        settings.sources.clear();
        tasks
            .send(Task::Scan {
                settings,
                seed: 6,
                browse: None,
            })
            .unwrap();
        let id = output_pending(receive());
        assert!(matches!(receive(), Event::Library { total: 0, .. }));
        assert!(matches!(receive(), Event::Preview { image: None, .. }));
        output_finished(receive(), id);
        assert!(!current.exists());
        assert!(!data.join(WALLPAPER).exists());
        assert!(first.exists() && second.exists());

        drop(tasks);
        fs::set_permissions(&second, original_permissions).unwrap();
        fs::remove_dir_all(temp).unwrap();
    }
}
