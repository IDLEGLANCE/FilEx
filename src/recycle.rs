#[cfg(windows)]
mod windows_recycle {
    use crate::windows_com::Apartment;
    use std::ffi::OsString;
    use std::fs::{File, symlink_metadata};
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::MetadataExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{E_ABORT, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION, FOF_NOERRORUI,
        FOF_NORECURSION, FOF_SILENT, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE, FileOperation,
        IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH, TSF_DELETE_RECYCLE_IF_POSSIBLE,
    };
    use windows::core::{HRESULT, PCWSTR, Ref, implement};

    #[derive(PartialEq)]
    pub struct SourceFile(BY_HANDLE_FILE_INFORMATION);

    impl SourceFile {
        pub fn inspect(path: &Path) -> io::Result<Self> {
            let metadata = symlink_metadata(path)?;
            if !metadata.is_file()
                || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return Err(io::Error::other("The source is not an ordinary file."));
            }
            let file = File::open(path)?;
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the file owns a valid handle and info is an initialized out buffer.
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .map_err(io::Error::other)?;
            // Reading the source can change its access time without changing the file.
            info.ftLastAccessTime = Default::default();
            Ok(Self(info))
        }

        pub fn recycle(self, path: &Path, cancel: Arc<AtomicBool>) -> io::Result<()> {
            let prefix = match path.components().next() {
                Some(Component::Prefix(prefix)) => prefix.kind(),
                _ => return Err(io::Error::other("The source path is not a drive path.")),
            };
            let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            let shell_path = match prefix {
                Prefix::VerbatimDisk(_) => &wide[4..],
                Prefix::Disk(_) => &wide[..],
                _ => return Err(io::Error::other("The source is not on a local drive.")),
            };
            let wide: Vec<u16> = shell_path.iter().copied().chain([0]).collect();
            let complete = Arc::new(AtomicBool::new(false));
            let _apartment = Apartment::initialize().map_err(io::Error::other)?;
            let sink: IFileOperationProgressSink = RecycleOnly {
                path: path.to_owned(),
                source: self,
                cancel,
                complete: Arc::clone(&complete),
            }
            .into();
            // SAFETY: COM is initialized on this thread. The path is null terminated and
            // remains alive until the operation returns. COM interfaces own their references.
            let result = unsafe {
                (|| -> windows::core::Result<()> {
                    let item: IShellItem =
                        SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None)?;
                    let operation: IFileOperation =
                        CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
                    operation.SetOperationFlags(
                        FOFX_RECYCLEONDELETE
                            | FOF_ALLOWUNDO
                            | FOF_SILENT
                            | FOF_NOERRORUI
                            | FOF_NOCONFIRMATION
                            | FOFX_EARLYFAILURE
                            | FOF_NO_CONNECTED_ELEMENTS
                            | FOF_NORECURSION,
                    )?;
                    operation.DeleteItem(&item, &sink)?;
                    operation.PerformOperations()?;
                    if operation.GetAnyOperationsAborted()?.as_bool() {
                        return Err(E_ABORT.into());
                    }
                    Ok(())
                })()
            };
            if complete.load(Ordering::Relaxed) {
                return Ok(());
            }
            result.map_err(io::Error::other)?;
            Err(io::Error::other(
                "Windows could not move the original to the Recycle Bin.",
            ))
        }
    }

    #[implement(IFileOperationProgressSink)]
    struct RecycleOnly {
        path: PathBuf,
        source: SourceFile,
        cancel: Arc<AtomicBool>,
        complete: Arc<AtomicBool>,
    }

    impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
        fn PreDeleteItem(&self, flags: u32, item: Ref<IShellItem>) -> windows::core::Result<()> {
            // Some locations cannot recycle. Veto any permanent-delete fallback and
            // recheck that the selected file wasn't replaced or modified during conversion.
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0
                || self.cancel.load(Ordering::Relaxed)
                || !SourceFile::inspect(&self.path).is_ok_and(|current| current == self.source)
            {
                return Err(E_ABORT.into());
            }
            // SAFETY: the shell returns a null-terminated CoTaskMem string.
            let actual_path = unsafe {
                let name = item.ok()?.GetDisplayName(SIGDN_FILESYSPATH)?;
                let actual = PathBuf::from(OsString::from_wide(name.as_wide()));
                CoTaskMemFree(Some(name.0.cast()));
                actual
            };
            if !actual_path
                .canonicalize()
                .is_ok_and(|actual| actual == self.path)
            {
                return Err(E_ABORT.into());
            }
            Ok(())
        }

        fn PostDeleteItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            result: HRESULT,
            recycled: Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            if result.is_ok() && !recycled.is_null() {
                self.complete.store(true, Ordering::Relaxed);
            }
            Ok(())
        }

        fn StartOperations(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> windows::core::Result<()> {
            Ok(())
        }
        fn PreRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PostRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PreMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PostMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PreCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PostCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> windows::core::Result<()> {
            Ok(())
        }
        fn PostNewItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> windows::core::Result<()> {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
            Ok(())
        }
        fn ResetTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> windows::core::Result<()> {
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        #[ignore = "uses the Windows Recycle Bin with disposable files in FILEX_TEST_RECYCLE_DIR"]
        fn windows_recycles_only_the_unchanged_source() {
            let base = std::env::var_os("FILEX_TEST_RECYCLE_DIR").expect("test scratch directory");
            let directory = tempfile::tempdir_in(base).unwrap();
            let source = directory.path().join("Grüße 日本語.wav");
            std::fs::write(&source, b"disposable test data").unwrap();
            let source = source.canonicalize().unwrap();
            let cancel = Arc::new(AtomicBool::new(true));
            let snapshot = SourceFile::inspect(&source).unwrap();
            assert!(snapshot.recycle(&source, Arc::clone(&cancel)).is_err());
            assert!(source.is_file());

            cancel.store(false, Ordering::Relaxed);
            let snapshot = SourceFile::inspect(&source).unwrap();
            std::fs::write(&source, b"updated test data with a different size").unwrap();
            assert!(snapshot.recycle(&source, Arc::clone(&cancel)).is_err());
            assert!(source.is_file());

            SourceFile::inspect(&source)
                .unwrap()
                .recycle(&source, cancel)
                .unwrap();
            assert!(!source.exists());
        }
    }
}

#[cfg(windows)]
pub use windows_recycle::SourceFile;

#[cfg(not(windows))]
pub struct SourceFile;

#[cfg(not(windows))]
impl SourceFile {
    pub fn inspect(_: &std::path::Path) -> std::io::Result<Self> {
        Err(std::io::Error::other(
            "Recycling originals is available on Windows only.",
        ))
    }

    pub fn recycle(
        self,
        _: &std::path::Path,
        _: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "Recycling originals is available on Windows only.",
        ))
    }
}
