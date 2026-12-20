use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

pub fn reveal_completed<'a>(
    completed: impl IntoIterator<Item = (&'a Path, &'a Path)>,
) -> Vec<io::Error> {
    #[cfg(windows)]
    let explorer_windows = windows_shell::open_windows().unwrap_or_default();
    #[cfg(windows)]
    let reveal_source = |path: &Path| {
        explorer_windows
            .get(path)
            .is_some_and(|&window| windows_shell::raise(window))
    };
    #[cfg(not(windows))]
    let reveal_source = |_: &Path| false;

    folders_to_open(completed, reveal_source)
        .into_iter()
        .filter_map(|path| open_folder(path).err())
        .collect()
}

fn folders_to_open<'a>(
    completed: impl IntoIterator<Item = (&'a Path, &'a Path)>,
    mut reveal_source: impl FnMut(&Path) -> bool,
) -> BTreeSet<&'a Path> {
    let mut revealed = BTreeMap::new();
    completed
        .into_iter()
        .filter_map(|(source, output)| {
            let source = source.parent()?;
            if *revealed
                .entry(source)
                .or_insert_with(|| reveal_source(source))
            {
                return None;
            }
            output.parent()
        })
        .collect()
}

#[cfg(windows)]
use windows_shell::open_folder;

#[cfg(not(windows))]
fn open_folder(_: &Path) -> io::Result<()> {
    Err(io::Error::other(
        "Opening folders is currently supported on Windows only.",
    ))
}

#[cfg(windows)]
mod windows_shell {
    use super::*;
    use crate::windows_com::Apartment;
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, PathBuf, Prefix};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, IServiceProvider};
    use windows::Win32::UI::Shell::{
        Folder2, IShellBrowser, IShellFolderViewDual, IShellWindows, IWebBrowserApp,
        SID_STopLevelBrowser, ShellWindows,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FLASHW_TRAY, FLASHWINFO, FlashWindowEx, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE,
        SetForegroundWindow, ShowWindowAsync,
    };
    use windows::core::Interface;

    pub(super) fn open_windows() -> windows::core::Result<BTreeMap<PathBuf, HWND>> {
        let _apartment = Apartment::initialize()?;
        // SAFETY: COM is initialized on the calling thread. All interfaces are released
        // before the apartment guard is dropped, and the snapshot contains only paths and HWNDs.
        unsafe {
            let shell: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
            let mut folders = BTreeMap::new();
            for index in 0..shell.Count()? {
                let entry = (|| -> windows::core::Result<_> {
                    let dispatch = shell.Item(&index.into())?;
                    let browser: IWebBrowserApp = dispatch.cast()?;
                    let services: IServiceProvider = dispatch.cast()?;
                    let shell_browser: IShellBrowser =
                        services.QueryService(&SID_STopLevelBrowser)?;
                    if !IsWindowVisible(shell_browser.GetWindow()?).as_bool() {
                        // Explorer registers background tabs too. Their frame currently
                        // displays another folder.
                        return Ok(None);
                    }
                    let view: IShellFolderViewDual = browser.Document()?.cast()?;
                    let folder: Folder2 = view.Folder()?.cast()?;
                    let item = folder.Self_()?;
                    if !item.IsFileSystem()?.as_bool() {
                        return Ok(None);
                    }
                    let path = PathBuf::from(OsString::from_wide(&item.Path()?));
                    Ok(Some((path, HWND(browser.HWND()?.0 as *mut _))))
                })();
                if let Ok(Some((path, window))) = entry
                    && let Ok(path) = path.canonicalize()
                {
                    folders.entry(path).or_insert(window);
                }
            }
            Ok(folders)
        }
    }

    pub(super) fn raise(window: HWND) -> bool {
        // SAFETY: these APIs tolerate stale HWNDs. FLASHWINFO is initialized and
        // its pointer is only used for the duration of the call.
        unsafe {
            if !IsWindow(Some(window)).as_bool() {
                return false;
            }
            if IsIconic(window).as_bool() {
                let _ = ShowWindowAsync(window, SW_RESTORE);
            }
            if !SetForegroundWindow(window).as_bool() {
                // Windows can reserve focus for another app. Signal the existing
                // Explorer window in the taskbar without opening a second copy.
                let _ = FlashWindowEx(&FLASHWINFO {
                    cbSize: size_of::<FLASHWINFO>() as u32,
                    hwnd: window,
                    dwFlags: FLASHW_TRAY,
                    uCount: 3,
                    dwTimeout: 0,
                });
            }
        }
        true
    }

    pub(super) fn open_folder(path: &Path) -> io::Result<()> {
        // Explorer needs an ordinary Win32 path. Preserve the UTF-16 spelling.
        let shell_path = match path.components().next() {
            Some(Component::Prefix(prefix)) => match prefix.kind() {
                Prefix::VerbatimDisk(_) => {
                    OsString::from_wide(&path.as_os_str().encode_wide().collect::<Vec<_>>()[4..])
                }
                Prefix::VerbatimUNC(..) => {
                    let mut wide = vec![b'\\' as u16; 2];
                    wide.extend(path.as_os_str().encode_wide().skip(8));
                    OsString::from_wide(&wide)
                }
                _ => path.as_os_str().to_owned(),
            },
            _ => path.as_os_str().to_owned(),
        };
        std::process::Command::new("explorer.exe")
            .arg(shell_path)
            .spawn()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_open_sources_and_opens_each_needed_output_once() {
        let completed = [
            ("open/a.txt", "first/a.html"),
            ("closed/b.txt", "second/b.html"),
            ("closed/c.txt", "second/c.html"),
            ("open/d.txt", "second/d.html"),
            ("other/e.txt", "second/e.html"),
        ];
        let mut checked = Vec::new();
        let targets = folders_to_open(
            completed.map(|(source, output)| (Path::new(source), Path::new(output))),
            |source| {
                checked.push(source.to_owned());
                source == Path::new("open")
            },
        );
        assert_eq!(targets, BTreeSet::from([Path::new("second")]));
        assert_eq!(
            checked,
            [Path::new("open"), Path::new("closed"), Path::new("other")]
        );
        assert!(folders_to_open([], |_| panic!("no completed files")).is_empty());
    }
}
