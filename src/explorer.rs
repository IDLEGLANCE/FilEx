use crate::AppWindow;
use crate::conversion::{ConversionError, Engine};
use crate::file_selection::inspect_paths;
use crate::formats::{self, Format};
use crate::history::{self, Entry, Status, Tool};
use crate::output_folder;
use crate::recycle::SourceFile;
use crate::settings::{self, OutputDirectories};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const CONVERT_FLAG: &str = "--convert-file";

/// Returns None for an ordinary app launch, or the exit status for a shell conversion.
pub fn handle_conversion(arguments: &[OsString]) -> Option<i32> {
    if arguments.first()? != CONVERT_FLAG {
        return None;
    }
    let result = parse_conversion(&arguments[1..]).and_then(|(format, path)| convert(format, path));
    Some(match result {
        Ok(None) => 0,
        Ok(Some(warning)) => {
            report("FilEx conversion", &warning, rfd::MessageLevel::Warning);
            0
        }
        Err(error) => {
            report(
                "FilEx could not convert the file",
                &error,
                rfd::MessageLevel::Error,
            );
            1
        }
    })
}

fn parse_conversion(arguments: &[OsString]) -> Result<(&'static Format, PathBuf), String> {
    let [format, input] = arguments else {
        return Err("Select one file and one output format.".into());
    };
    let format = formats::find(format).ok_or("Unsupported output format.")?;
    let input = PathBuf::from(input);
    if !input.is_absolute() {
        return Err("The input path must be absolute.".into());
    }
    Ok((format, input))
}

fn convert(format: &Format, path: PathBuf) -> Result<Option<String>, String> {
    let imported = inspect_paths(vec![path]);
    let input = imported.files.first().ok_or_else(|| {
        imported
            .rejected
            .into_iter()
            .next()
            .unwrap_or_else(|| "No readable file selected.".into())
    })?;
    let settings = settings::load_current()
        .map_err(|error| format!("Could not load output settings.\n\n{error}"))?;
    let engine = Engine::locate()?;
    let kind = Engine::detect(Some(&engine), &input.path);
    if !format.supports(kind) {
        return Err(format!(
            "{} is unavailable for this source ({}). Open FilEx to see compatible formats.",
            format.label,
            kind.label()
        ));
    }
    if formats::is_own_format(format, &input.path) {
        return Err(format!("This file is already a {} file.", format.label));
    }
    let source = settings
        .recycle_originals
        .then(|| SourceFile::inspect(&input.path));
    let folder = OutputDirectories::new(settings.clone())
        .for_input(&input.path)
        .map_err(|error| format!("Could not prepare the output folder.\n\n{error}"))?;
    let cancel = Arc::new(AtomicBool::new(false));
    let target = format.extension.to_uppercase();
    let output = match engine.convert_with(
        &input.path,
        Some(&folder),
        format,
        settings.collision,
        settings.watermark,
        &cancel,
        |_| {},
    ) {
        Ok(output) => {
            history::record(
                settings.keep_history,
                [Entry::new(Tool::Convert, Status::Done, &input.path).with_output(&output)],
            );
            output
        }
        Err(ConversionError::Skipped) => {
            history::record(
                settings.keep_history,
                [Entry::new(Tool::Convert, Status::Skipped, &input.path)
                    .with_target(&target)
                    .with_detail("Output already exists")],
            );
            return Ok(Some(
                "The output already exists. The file was skipped.".into(),
            ));
        }
        Err(ConversionError::Cancelled) => return Err("The conversion was cancelled.".into()),
        Err(ConversionError::Failed(error)) => {
            history::record(
                settings.keep_history,
                [Entry::new(Tool::Convert, Status::Failed, &input.path)
                    .with_target(&target)
                    .with_detail(error.chars().take(200).collect::<String>())],
            );
            return Err(error.chars().take(900).collect());
        }
    };

    let mut warnings = Vec::new();
    if let Some(source) = source {
        let result = source.and_then(|source| {
            if !output.is_file() {
                return Err(std::io::Error::other(
                    "The converted file is no longer available.",
                ));
            }
            source.recycle(&input.path, cancel)
        });
        if let Err(error) = result {
            warnings.push(format!("Could not recycle the original: {error}"));
        }
    }
    if settings.open_output_folder {
        let errors = output_folder::reveal_completed([(input.path.as_path(), output.as_path())]);
        warnings.extend(
            errors
                .into_iter()
                .map(|error| format!("Could not open the output folder: {error}")),
        );
    }
    if warnings.is_empty() && settings.notify_when_finished {
        // No window is open here, so the completion notification is always shown when enabled.
        let name = output
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        crate::shell::notify_and_wait(
            "FilEx",
            &format!("Converted to {}: {name}", format.label),
            std::time::Duration::from_secs(7),
        );
    }
    Ok((!warnings.is_empty())
        .then(|| format!("Saved to:\n{}\n\n{}", output.display(), warnings.join("\n"))))
}

fn report(title: &str, message: &str, level: rfd::MessageLevel) {
    rfd::MessageDialog::new()
        .set_title(title)
        .set_description(message)
        .set_level(level)
        .show();
}

pub fn input_path(arguments: impl IntoIterator<Item = OsString>) -> Option<PathBuf> {
    let mut args = arguments.into_iter();
    if args.next()? != "--open-file" {
        return None;
    }
    let path = PathBuf::from(args.next()?);
    (path.is_absolute() && args.next().is_none()).then_some(path)
}

#[cfg(windows)]
mod registry {
    use super::*;
    use crate::show_message;
    use slint::ComponentHandle;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
    };
    use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    use windows::core::{HSTRING, PCWSTR};

    const VERB_KEY: &str = r"Software\Classes\*\shell\FilEx.Convert";
    const MENU_LABEL: &str = "Convert with FilEx";

    fn read_value(key: &str, name: PCWSTR) -> io::Result<Option<OsString>> {
        let key = HSTRING::from(key);
        let mut size = 0;
        // SAFETY: name is null or points to a null-terminated string. First query the size.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key,
                name,
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(None);
        }
        check(status)?;
        let mut data = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: the initialized buffer has at least size bytes; Windows bounds the write.
        check(unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut size),
            )
        })?;
        let end = data
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(data.len());
        Ok(Some(OsString::from_wide(&data[..end])))
    }

    fn check(status: WIN32_ERROR) -> io::Result<()> {
        if status.0 == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(status.0 as i32))
        }
    }

    fn write_value(key: &str, name: PCWSTR, value: &OsStr) -> io::Result<()> {
        let key = HSTRING::from(key);
        let value = HSTRING::from(value);
        // SAFETY: HSTRING includes a trailing UTF-16 null, included in the byte count.
        check(unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &key,
                name,
                REG_SZ.0,
                Some(value.as_ptr().cast()),
                ((value.len() + 1) * 2) as u32,
            )
        })
    }

    fn command(executable: &std::path::Path, format: &Format) -> OsString {
        // Win32 file names cannot contain quotes. Use a direct executable invocation.
        let mut command = OsString::from("\"");
        command.push(executable);
        command.push(format!("\" {CONVERT_FLAG} {} \"%1\"", format.id));
        command
    }

    fn format_key(index: usize, format: &Format) -> String {
        format!(r"{VERB_KEY}\shell\{index:02}-{}", format.id)
    }

    fn icon_location(executable: &std::path::Path) -> OsString {
        let mut location = OsString::from("\"");
        location.push(executable);
        location.push("\",-1");
        location
    }

    fn applies_to(format: Option<&Format>) -> String {
        let extensions = formats::EXPLORER_INPUTS
            .iter()
            .filter(|(kind, _)| format.is_none_or(|format| format.supports(*kind)))
            .flat_map(|(_, extensions)| *extensions)
            // A file is never offered a conversion to its own format.
            .filter(|extension| format.is_none_or(|format| !formats::same_extension(format, extension)))
            .map(|extension| format!(r#"=".{}""#, extension))
            .collect::<Vec<_>>()
            .join(" OR ");
        format!("System.FileExtension:({extensions})")
    }

    fn is_enabled(executable: &std::path::Path) -> io::Result<bool> {
        if read_value(VERB_KEY, windows::core::w!("MUIVerb"))?.as_deref()
            != Some(OsStr::new(MENU_LABEL))
            || read_value(VERB_KEY, windows::core::w!("SubCommands"))?.as_deref()
                != Some(OsStr::new(""))
            || read_value(VERB_KEY, windows::core::w!("AppliesTo"))?.as_deref()
                != Some(OsStr::new(&applies_to(None)))
            || read_value(VERB_KEY, windows::core::w!("Icon"))?.as_ref()
                != Some(&icon_location(executable))
        {
            return Ok(false);
        }
        for (index, format) in formats::all().enumerate() {
            let key = format_key(index, format);
            if read_value(&key, windows::core::w!("AppliesTo"))?.as_deref()
                != Some(OsStr::new(&applies_to(Some(format))))
                || read_value(&format!(r"{key}\command"), PCWSTR::null())?.as_ref()
                    != Some(&command(executable, format))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn remove_verb() -> io::Result<()> {
        // SAFETY: only the application's dedicated menu subtree is removed.
        let status = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(VERB_KEY)) };
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            check(status)
        }
    }

    fn set_enabled(executable: &std::path::Path, enabled: bool) -> io::Result<()> {
        if enabled {
            remove_verb()?;
            let result = (|| {
                write_value(
                    VERB_KEY,
                    windows::core::w!("MultiSelectModel"),
                    OsStr::new("Single"),
                )?;
                for (index, format) in formats::all().enumerate() {
                    let key = format_key(index, format);
                    write_value(&key, windows::core::w!("MUIVerb"), OsStr::new(format.label))?;
                    write_value(
                        &key,
                        windows::core::w!("AppliesTo"),
                        OsStr::new(&applies_to(Some(format))),
                    )?;
                    write_value(
                        &key,
                        windows::core::w!("MultiSelectModel"),
                        OsStr::new("Single"),
                    )?;
                    write_value(
                        &format!(r"{key}\command"),
                        PCWSTR::null(),
                        &command(executable, format),
                    )?;
                }
                write_value(
                    VERB_KEY,
                    windows::core::w!("AppliesTo"),
                    OsStr::new(&applies_to(None)),
                )?;
                // An empty SubCommands value tells Explorer to use the local shell subkeys.
                write_value(VERB_KEY, windows::core::w!("SubCommands"), OsStr::new(""))?;
                write_value(
                    VERB_KEY,
                    windows::core::w!("Icon"),
                    &icon_location(executable),
                )?;
                write_value(
                    VERB_KEY,
                    windows::core::w!("MUIVerb"),
                    OsStr::new(MENU_LABEL),
                )
            })();
            if let Err(error) = result {
                let _ = remove_verb();
                return Err(error);
            }
        } else {
            remove_verb()?;
        }
        // SAFETY: association change notifications take no payload.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
        Ok(())
    }

    pub fn connect(ui: &AppWindow) {
        let executable = match std::env::current_exe() {
            Ok(executable) => executable,
            Err(error) => {
                ui.set_explorer_menu_hint(
                    format!("Explorer integration unavailable: {error}").into(),
                );
                return;
            }
        };
        ui.set_explorer_menu_hint("Convert directly from Show more options".into());
        let menu_status = (|| {
            let was_enabled = read_value(VERB_KEY, windows::core::w!("MUIVerb"))?.as_deref()
                == Some(OsStr::new(MENU_LABEL));
            if was_enabled && !is_enabled(&executable)? {
                set_enabled(&executable, true)?;
            }
            is_enabled(&executable)
        })();
        match menu_status {
            Ok(enabled) => ui.set_explorer_menu_enabled(enabled),
            Err(error) => {
                ui.set_explorer_menu_hint(
                    format!("Explorer integration unavailable: {error}").into(),
                );
                return;
            }
        }
        ui.set_explorer_menu_available(true);
        let weak = ui.as_weak();
        ui.on_change_explorer_menu(move |enabled| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_converting() || ui.get_dialog_open() {
                return;
            }
            match set_enabled(&executable, enabled) {
                Ok(()) => ui.set_explorer_menu_enabled(enabled),
                Err(error) => {
                    if let Ok(actual) = is_enabled(&executable) {
                        ui.set_explorer_menu_enabled(actual);
                    }
                    show_message(
                        &ui,
                        "Could not update the Explorer menu",
                        &error.to_string(),
                        true,
                    );
                }
            }
        });
    }
}

#[cfg(windows)]
pub use registry::connect;

#[cfg(not(windows))]
pub fn connect(_: &AppWindow) {}
