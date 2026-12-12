# Video Merger Pro 🎬

A fast, lightweight native **Rust** desktop application (built with `egui`/`eframe`) that merges multiple video clips into a single file with zero runtime DLL dependencies.

The application dynamically analyzes incoming media streams: if codecs and formats match, it merges clips instantly via **lossless stream-copying** without re-encoding; if formats or resolutions vary, it automatically rescales, pads, and transcodes them into an optimized 1080p MP4.

---

## Features

- **Native Rust Single Binary**: Rewritten from C++/Qt 6 to pure Rust (`eframe`/`egui`) — dramatically smaller footprint (~5 MB installer vs ~45 MB), instant startup, memory-safe, and zero Qt runtime DLLs.
- **Folder & File Ingestion**: Import files individually, via multi-select, or by dragging and dropping files and entire directory trees directly onto the window.
- **Visual Reordering**: Reorder clips via drag-and-drop inside the queue or using the Move Up / Move Down (`▲`/`▼`) buttons.
- **Embedded Clip Preview**: Built-in frame preview, playback, and interactive scrubbing powered directly by FFmpeg & FFprobe — plus instant codec and resolution metadata display.
- **Smart Concat Engine**:
  - **Zero Loss / Ultra Fast**: Performs instant stream-copy concatenation (`-c copy`) when video/audio codecs and containers match.
  - **Dynamic Fallback**: Automatically rescales, pads, and transcodes mixed resolutions or incompatible codecs to standardized 1080p H.264/AAC MP4 with selectable quality presets (`Fast`, `High Quality`, `Draft`).
- **Automated FFmpeg Bootstrapping**: Automatically detects local, AppData, or system `PATH` FFmpeg binaries. If missing on Windows, offers to download and extract an official 64-bit build directly in-app.
- **In-App Auto-Updates**: Queries GitHub Releases on launch (and via `Help → Check for Updates...`) with pure-Rust TLS, live MB/percentage progress, and seamless in-place Inno Setup upgrades.
- **Light & Dark Themes**: Clean modern interface with an instant Light/Dark theme toggle in the `View` menu.
- **Safety First**: Prevents overwriting input files, confirms before overwriting existing outputs, uses unique temporary concat lists, and handles special characters in file paths safely.

---

## Supported Formats

- **Input**: `.mp4`, `.mkv`, `.avi`, `.mov`, `.ts`, `.flv`, `.webm`, `.wmv`, `.m4v`
- **Output**: `.mp4` (H.264 / AAC with `+faststart`)

---

## Building from Source

### Prerequisites
- [Rust](https://rustup.rs/) (stable toolchain, 1.80+)
- FFmpeg & FFprobe (optional at build time; auto-bootstrapped at runtime on Windows)

### Build & Run
```bash
git clone https://github.com/ripsnortntear/VideoMergerPro.git
cd VideoMergerPro
cargo run --release
```

### Run Tests
```bash
cargo test
```

### Creating the Windows Installer
Install [Inno Setup 6](https://jrsoftware.org/isinfo.php), build the release binary, and compile `installer.iss`:
```powershell
cargo build --release
"C:\Program Files (x86)\Inno Setup 6\ISCC.exe" installer.iss
```
The installer will be generated in `Output\VideoMergerPro_Setup_v2.0.0.exe`.

---

## Technology Stack

- **Language**: Rust (2021 edition)
- **GUI Framework**: `eframe` / `egui`
- **HTTP / TLS**: `ureq` (rustls)
- **Media Engine**: FFmpeg & FFprobe
- **Packaging**: Inno Setup 6 & GitHub Actions

---

## License

This project is licensed under the GNU General Public License v3.0 (GPLv3). See the [LICENSE](LICENSE) file for details.
