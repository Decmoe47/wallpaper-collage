# Wallpaper Collage

[简体中文](README.md) · English · [日本語](README.ja.md)

Turn local images into a desktop wallpaper. Mix landscape and portrait images to give vertical artwork a place on a wide screen.

![Wallpaper Collage showing five images on the canvas](assets/example_screenshot.en.png)

## Features

- **Automatic layout** picks images of different sizes and orientations and arranges them to minimize empty space.
- **Layout controls** let you set the image count range, spacing, emphasis on the main image, and background color.
- **Library** supports JPG, JPEG, PNG, WebP, and BMP files. Add files or folders, scan subfolders, search by file name, open file locations, and exclude images.
- **Image fitting** keeps each image in full view or crops it slightly to fill its space.
- **Export** at your primary display’s resolution or a custom size. Save as PNG, JPEG, or WebP, or set the wallpaper directly in Windows.
- **Scheduling** creates new layouts at regular intervals. Apply them automatically or save them to a folder.
- **Lock screen** can follow the current collage or the independent random schedule. Neither requires an output folder. Enabling one turns off the other and displays a warning if they conflict.
- **Independent random schedule** updates the latest collage in a folder on its own timer. Copy or hard-link the result and optionally the originals. It shares the single-image cooldown and leaves the desktop and preview unchanged.
- **System tray** mode closes the WebView2 window while Rust continues running scheduled tasks. Memory use can drop from roughly 130–160 MB to about 5 MB, depending on your system.

## Download

Download `wallpaper-collage-windows-x64.exe` from the [latest release](../../releases/latest) and run it directly. No installation is required.

Requires Windows 10 or 11 (x64) and the Microsoft Edge WebView2 Runtime. If Windows reports that `VCRUNTIME140.dll` is missing, install the [Microsoft Visual C++ x64 Redistributable](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist).

## Getting started

The app follows your Windows display language by default. It uses Simplified Chinese for Chinese, Japanese for Japanese, and English otherwise. Changes under **Settings → Language** take effect immediately and persist across restarts.

1. Open **Sources** and add images or folders. Enable **Include subfolders** to scan nested folders.
2. Open **Layout & size** to set the image count (1–16), single-image probability, spacing, emphasis, and cropping.
   - **Single image (%)** defaults to 0%, which uses the count range. A draw of 1 uses the same eligibility and cooldown rules as single-image mode. If no image fits, the app uses 2 images when allowed or skips the run with a message. At 100%, the app only uses eligible single images. If none qualify, it shows a message and skips that run. At intermediate values, it chooses at random according to the percentage and falls back to a collage if needed.
   - Once used alone, an image is excluded from both modes for the next 10 generations. If there are too few images, the app brings back the oldest ones first. You can still replay any entry in **History**.
   - Each dimension must be at least 80% of the target, and scaling to fill without stretching must crop at most 5% of the image area. Single images use **Crop to fill** as configured, with no spacing. Both manual and scheduled results appear in **History**.
3. Select **Shuffle** to try another layout. Set the minimum and maximum to the same value for a fixed image count.
4. Select **Set wallpaper** to apply the result or **Save as** to choose a format and export it.

In **Library**, search by file name and exclude images from future collages. Exclusions are saved locally.

Settings and the image index live in `%LOCALAPPDATA%\WallpaperCollage` and remain available when you move or replace the executable.

## Build

The app uses Rust, Tauri 2, React, and Fluent UI v9. Building on Windows requires Node.js 22.12+, the Rust MSVC toolchain, Visual Studio C++ Build Tools, and the Windows SDK.

```powershell
npm ci
npm run build
cargo build --release --locked
cargo test --locked
```

The executable is written to `target/release/wallpaper-collage.exe`.

## Release

The release version comes from `package.version` in `Cargo.toml`.

1. Update the version and run `cargo check` to sync `Cargo.lock`. The lockfile may stay unchanged if dependencies have not changed.
2. Commit the version change.
3. Create and push a matching tag, such as `v1.2.0`.

GitHub Actions checks the tag against the Cargo version on a Windows runner, runs tests, builds the x64 executable, and publishes a GitHub Release with `wallpaper-collage-windows-x64.exe` and automatically generated release notes.

Local builds show a `-dev` suffix and the short Git commit hash when available. Uncommitted changes to tracked files add `.dirty`.
