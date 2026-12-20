<div align="center">

<img src="docs/header.png" alt="FilEx: convert, compress and clean your files. Offline, on your PC." width="100%">

[![Version](https://img.shields.io/badge/version-26.12.2.1-333333?labelColor=ffffff)](../../releases)
[![Plattform](https://img.shields.io/badge/plattform-Windows%2010%20%7C%2011-333333?labelColor=ffffff)](#install)
[![Made with Rust](https://img.shields.io/badge/made%20with-Rust-333333?labelColor=ffffff)](https://www.rust-lang.org)
[![UI Slint](https://img.shields.io/badge/ui-Slint-333333?labelColor=ffffff)](https://slint.dev)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-333333?labelColor=ffffff)](LICENSE)

[Download](../../releases) · [Features](#features) · [Usage](#usage) · [Build](#build-from-source) · [License](#license)

---

## Features

| | |
| --- | --- |
| **Convert** | Images, video and audio. Per-file or per-group formats, batch queue with progress and cancel. |
| **Compress** | JPEG, PNG, WebP and GIF with a live before/after preview, shared zoom and exact sizes. |
| **Image tools** | White-box caption, background removal and an optional quality slider. |
| **Remove metadata** | Pick EXIF, GPS, IPTC, XMP and comment fields one by one. The result is verified after saving. |
| **History** | Search and filter finished jobs, open the result or its folder, repeat a job. |
| **Shell integration** | Optional Explorer context menu, tray icon, start with Windows. |

**Private by design.** No account, no telemetry, no uploads. Files never leave your PC.

## Install

Download `FilEx-Setup.exe` from [Releases](../../releases). It installs per user, needs no admin rights, adds a Start menu entry and updates older installs.

> [!NOTE]
> The builds are not code-signed yet, so Windows SmartScreen may warn on first start. Choose **More info → Run anyway**.

Uninstall via **Settings → Apps**. The uninstaller removes the context menu and autostart entries and asks whether to keep your settings and history.

## Usage

**Convert.** Drop files onto the window, choose a format per file or group, press **Convert**. Existing files are never overwritten, and unfinished output is removed on cancel or error.

<details>
<summary><b>Supported formats</b></summary>

| Type | Output |
| :--- | :--- |
| Images | PNG, JPG, WebP, AVIF, BMP, TIFF, GIF, ICO |
| Video | MP4 (H.264, HEVC, AV1), MKV, MOV |
| Audio | MP3, WAV, M4A (AAC or ALAC) |

Inputs cover far more: the file content is detected, not just the extension.

</details>

**Tools.** *Compress* takes a file or a web link and saves a smaller copy. *Image tools* adds a caption, removes a background or enables the quality slider. *Remove metadata* shows every field it finds and lets you tick what to drop. Technical fields (size, orientation, colour profile) are protected so the picture stays unchanged.

<details>
<summary><b>Settings overview</b></summary>

| Page | Options |
| :--- | :--- |
| General | Start page, completion notification, remember window, start with Windows, run in the tray (the close button hides to it) |
| Files & output | Destination, existing-file handling, `-FilEx` name suffix, batch folders, open folder when done, history, recycle originals, context menu, default formats |
| Appearance | Animations and glass material |
| About | Versions of FilEx, FFmpeg and ExifTool, licenses, data folder, update check |

Settings are saved automatically in `%LOCALAPPDATA%\FilEx\settings.json`.

</details>

<details>
<summary><b>Privacy details</b></summary>

FilEx works offline. Network use is opt-in only: a web link in Compress downloads that image, and the optional update check asks GitHub for the newest release. FFmpeg and ExifTool run as hidden local processes and get file paths as arguments, never through a shell.

</details>

## Build from source

Needs Windows, Rust stable (MSVC, 1.95+) and the Visual Studio Build Tools (C++ workload, Windows SDK).

<table align="center">
<tr>
<td>

```powershell
cargo run
cargo test --release
cargo clippy --release --all-targets -- -D warnings
```

</td>
</tr>
</table>

`tools/ffmpeg` and `tools/exiftool` hold the bundled programs and are not in the repository. Download them as described in each folder's `FilEx-NOTICE.txt`.

Packaging (needs [Inno Setup 7](https://jrsoftware.org/isinfo.php)):

<table align="center">
<tr>
<td>

```powershell
.\installer\Build-Release.ps1     # FilEx.exe, without local paths
.\installer\Build-Installer.ps1   # FilEx-Setup.exe
```

</td>
</tr>
</table>

## Versions

Versions follow `YY.MM.N`, for example `26.12.1`:

| Part | Meaning | In `26.12.1` |
| --- | :--- | :--- |
| `26` | Year | 2026 |
| `12` | Month | December |
| `1` | Running number within that month | the first release |

A higher number is always newer: `26.12.2` comes after `26.12.1`, and `27.1.1` after `26.12.9`. Your installed version is shown in **Settings → About**.

<details>
<summary><b>Project layout</b></summary>

| Path | Contents |
| :--- | :--- |
| `src/` | Rust: conversion, compression, metadata, history, settings, Windows integration |
| `ui/` | Slint user interface and icons |
| `installer/` | Packaging scripts and the Inno Setup script |
| `licenses/` | Licenses of the linked libraries |
| `tools/` | Notices for the bundled FFmpeg and ExifTool |

</details>

## License

FilEx is free software under the **GNU GPL v3 or later**, see [LICENSE](LICENSE). It is provided as is, without warranty.

| Component | License |
| --- | --- |
| [Slint](https://slint.dev) | GPL-3.0 |
| [FFmpeg](https://ffmpeg.org) 9.1 (Gyan essentials build, separate program) | GPL-3.0, built with `--enable-gpl --enable-version3` (x264, x265). [Source](https://github.com/FFmpeg/FFmpeg/commit/74e4393595), [build](https://www.gyan.dev/ffmpeg/builds/) |
| [ExifTool](https://exiftool.org) | Perl Artistic License or GPL |
| Rust crates | MIT, Apache-2.0, MPL-2.0 and others, see [licenses/THIRDPARTY.md](licenses/THIRDPARTY.md) |

Some video and audio codecs may be covered by patents in your country.

</div>
