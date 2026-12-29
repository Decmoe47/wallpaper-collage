# 壁纸拼贴

简体中文 · [English](README.en.md) · [日本語](README.ja.md)

把本地图片排成一张桌面壁纸。横图、竖图可以混合使用，不必再为竖屏插画寻找合适的展示方式。

![壁纸拼贴截图](assets/example_screenshot.png)

## 功能

- **自动排版**：混合不同尺寸和方向的图片，生成不规则拼贴布局，会智能选择图片，尽可能拼出无缝隙的排版。
- **布局调整**：设置图片数量范围、间距、主图大小和空隙背景色。
- **图片库**：添加 JPG、JPEG、PNG、WebP、BMP 图片或文件夹，可扫描子文件夹、按文件名搜索、查看原图位置和排除不需要的图片。
- **多种填充方式**：完整显示图片，或使用轻度裁剪适配版面。
- **导出与应用**：按主显示器分辨率或自定义尺寸生成壁纸，可导出 PNG、JPEG、WebP，也可以直接设为 Windows 桌面壁纸。
- **定时生成**：按设定间隔重新拼贴，可自动更换桌面壁纸，或将结果保存到指定目录；支持最小化到系统托盘。
- **后台运行**：缩到托盘后销毁 WebView2 窗口，Rust 后台继续执行定时任务。前台运行时内存占用约 130–160 MB，缩到托盘后可降至约 5 MB，实际占用因环境而异。

## 下载

前往 [Releases](../../releases/latest) 下载最新版：

`wallpaper-collage-windows-x64.exe`

适用于 Windows 10 / 11（x64）。需要 Microsoft Edge WebView2 Runtime。程序无需安装，下载后直接运行。

如果启动时提示缺少 `VCRUNTIME140.dll`，请安装微软提供的 [Visual C++ x64 运行库](https://learn.microsoft.com/zh-cn/cpp/windows/latest-supported-vc-redist)。

## 使用

界面默认跟随 Windows 显示语言。中文系统使用简体中文，日文系统使用日文，其他系统使用英文。可在「设置 → 语言」中随时切换，立即生效并记住选择。

1. 添加图片或图片文件夹。需要包含子目录时，开启「包含子文件夹」。
2. 设置拼贴张数（1–16 张）、单图概率、图片间距、主图大小和填充方式。
   - 单图概率默认 0%，按拼贴张数随机。抽到 1 张时沿用单图筛选和冷却规则。没有匹配时，若范围允许则改用 2 张，固定 1 张则提示并跳过。100% 只用匹配的单图，没有匹配时提示并跳过本次生成。中间值按概率随机选择单图，未匹配时改用拼贴。
   - 用作单图的图片在接下来 10 次生成中会从单图和拼贴候选中暂时排除。图片不足时优先恢复最早用过的图片。手动回放历史不受限制。
   - 单图的宽、高均需达到目标的 80%，按比例铺满时裁掉的面积不超过 5%。单图不留拼贴间距，沿用裁剪填充设置。手动和定时生成的单图都会记入历史。
3. 点击「重新拼贴」查看新布局；将最少张数和最多张数设为相同数值，可以固定图片数量。
4. 点击「设为壁纸」直接应用，或点击「另存为」选择格式并导出。

图片库中可以搜索文件名，也可以排除不想参与拼贴的图片。排除记录会保存在本地设置中。

Windows 将设置和图片索引保存在 `%LOCALAPPDATA%\WallpaperCollage`，移动或替换 exe 后可以继续使用这些数据。

## 构建

项目使用 Rust 和 Tauri 2 + React + Fluent UI v9。构建 Windows 版本需要 Node.js 22.12+、Rust MSVC 工具链、Visual Studio C++ 生成工具及 Windows SDK。

```powershell
npm ci
npm run build
cargo build --release --locked
cargo test --locked
```

构建产物位于 `target/release/wallpaper-collage.exe`。

## 发布

版本号以 `Cargo.toml` 中的 `package.version` 为准。发布时：

1. 更新 `Cargo.toml` 的版本号，并运行一次 `cargo check` 以同步 `Cargo.lock`（如果依赖没有变化，锁文件内容可能不变）。
2. 提交版本变更。
3. 创建并推送与版本号一致的标签，例如 `v1.2.0`。

GitHub Actions 会在 Windows runner 上校验标签与 Cargo 版本、运行测试、构建 x64 可执行文件，并创建 GitHub Release。Release 附带 `wallpaper-collage-windows-x64.exe` 和自动生成的变更记录。

本地构建显示为开发版本（`-dev`）；如果构建时存在 Git 提交，还会附带短提交号。已跟踪文件有未提交修改时，版本号会额外标记 `.dirty`。
