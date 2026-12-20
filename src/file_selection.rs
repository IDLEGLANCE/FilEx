use crate::formats::{self, Format, Group, InputKind};
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    pub detail: String,
    pub kind: InputKind,
    pub target_override: Option<&'static Format>,
}

impl LocalFile {
    pub fn display_path(&self) -> String {
        let text = self.path.to_string_lossy();
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{unc}")
        } else {
            text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
        }
    }
}

#[derive(Default)]
pub struct ImportBatch {
    pub files: Vec<LocalFile>,
    pub rejected: Vec<String>,
}

/// Inspect metadata on a worker; never read whole files or modify their contents.
pub fn inspect_paths(paths: Vec<PathBuf>) -> ImportBatch {
    let mut batch = ImportBatch::default();
    for path in paths {
        let label = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        let result = (|| {
            if formats::is_txt(&path) {
                return Err(formats::TXT_UNSUPPORTED.to_owned());
            }
            let canonical = path.canonicalize().map_err(|e| e.to_string())?;
            if formats::is_txt(&canonical) {
                return Err(formats::TXT_UNSUPPORTED.to_owned());
            }
            if !canonical.is_file() {
                return Err("folders and non-regular files are not supported yet".to_owned());
            }
            let file = File::open(&canonical).map_err(|e| e.to_string())?;
            let metadata = file.metadata().map_err(|e| e.to_string())?;
            let format = canonical
                .extension()
                .filter(|ext| !ext.is_empty())
                .map(|ext| ext.to_string_lossy().to_uppercase())
                .unwrap_or_else(|| "FILE".to_owned());
            Ok(LocalFile {
                name: canonical
                    .file_name()
                    .unwrap_or(canonical.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
                detail: format!("{}  ·  {}", format, format_size(metadata.len())),
                path: canonical,
                kind: InputKind::Unknown,
                target_override: None,
            })
        })();
        match result {
            Ok(file) => batch.files.push(file),
            Err(reason) => batch.rejected.push(format!("{label}: {reason}")),
        }
    }
    batch
}

#[derive(Default)]
pub struct FileSelection {
    files: Vec<LocalFile>,
    paths: HashSet<PathBuf>,
    generation: u64,
    groups: [GroupSelection; Group::ALL.len()],
    preferred_formats: [Option<&'static Format>; Group::ALL.len()],
}

#[derive(Default)]
pub struct GroupSelection {
    pub count: usize,
    pub options: Vec<&'static Format>,
    pub target: Option<&'static Format>,
    batch_target: Option<&'static Format>,
}

impl FileSelection {
    pub fn files(&self) -> &[LocalFile] {
        &self.files
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn group(&self, group: Group) -> &GroupSelection {
        &self.groups[group.index()]
    }

    pub fn set_target(&mut self, group: Group, id: &str) -> bool {
        let selection = &mut self.groups[group.index()];
        let Some(format) = selection.options.iter().find(|format| format.id == id) else {
            return false;
        };
        selection.target = Some(format);
        selection.batch_target = Some(format);
        true
    }

    pub fn set_preferred_formats(
        &mut self,
        preferred: [Option<&'static Format>; Group::ALL.len()],
    ) {
        self.preferred_formats = preferred;
        self.refresh_groups();
    }

    pub fn set_file_target(&mut self, index: usize, id: &str) -> bool {
        let Some(file) = self.files.get_mut(index) else {
            return false;
        };
        if id.is_empty() {
            file.target_override = None;
        } else {
            let Some(target) = formats::find(id.as_ref()).filter(|target| {
                target.supports(file.kind) && !formats::is_own_format(target, &file.path)
            }) else {
                return false;
            };
            file.target_override = Some(target);
        }
        true
    }

    fn target_for(&self, file: &LocalFile) -> Option<&'static Format> {
        let group = Group::from_input(file.kind)?;
        file.target_override
            .or(self.group(group).target)
            .filter(|target| {
                target.supports(file.kind) && !formats::is_own_format(target, &file.path)
            })
    }

    pub fn conversion_plan(&self) -> Vec<(PathBuf, &'static Format)> {
        self.files
            .iter()
            .filter_map(|file| {
                self.target_for(file)
                    .map(|target| (file.path.clone(), target))
            })
            .collect()
    }

    pub fn ready_count(&self) -> usize {
        self.files
            .iter()
            .filter(|file| self.target_for(file).is_some())
            .count()
    }

    fn refresh_groups(&mut self) {
        let mut kinds: [Vec<InputKind>; Group::ALL.len()] = Default::default();
        let mut paths: [Vec<&Path>; Group::ALL.len()] = Default::default();
        for file in &self.files {
            if let Some(group) = Group::from_input(file.kind) {
                kinds[group.index()].push(file.kind);
                paths[group.index()].push(&file.path);
            }
        }
        for group in Group::ALL {
            let selection = &mut self.groups[group.index()];
            let kinds = &kinds[group.index()];
            // A group never offers a format that one of its own files already has.
            let options = formats::for_selection(kinds)
                .into_iter()
                .filter(|format| {
                    !paths[group.index()]
                        .iter()
                        .any(|path| formats::is_own_format(format, path))
                })
                .collect::<Vec<_>>();
            if kinds.is_empty() {
                selection.batch_target = None;
            }
            selection.target = [
                selection.batch_target.map(|target| target.id),
                self.preferred_formats[group.index()].map(|target| target.id),
                Some(group.preferred_output()),
            ]
            .into_iter()
            .flatten()
            .find_map(|id| options.iter().copied().find(|format| format.id == id))
            .or_else(|| options.first().copied());
            selection.count = kinds.len();
            selection.options = options;
        }
    }

    /// Returns (added, duplicate); canonical paths are the source of identity.
    pub fn append(&mut self, files: Vec<LocalFile>) -> (usize, usize) {
        let mut added = 0;
        let mut duplicates = 0;
        for file in files {
            if self.paths.insert(file.path.clone()) {
                self.files.push(file);
                added += 1;
            } else {
                duplicates += 1;
            }
        }
        if added > 0 {
            self.refresh_groups();
        }
        (added, duplicates)
    }

    pub fn remove(&mut self, index: usize) -> bool {
        if index >= self.files.len() {
            return false;
        }
        let file = self.files.remove(index);
        self.paths.remove(&file.path);
        self.refresh_groups();
        true
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Path) -> bool) {
        self.files.retain(|file| {
            if keep(&file.path) {
                return true;
            }
            self.paths.remove(&file.path);
            false
        });
        self.refresh_groups();
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.paths.clear();
        self.groups = Default::default();
        // A pending import must not repopulate a selection the user cleared.
        self.generation = self.generation.wrapping_add(1);
    }
}

pub(crate) fn format_size(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < units.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mixed_batch_uses_separate_targets_and_leaves_unsupported_files_in_the_selection() {
        let media = [
            ("clip.mp4", InputKind::Video { audio: true }),
            ("photo.bmp", InputKind::Image),
            ("photo.jpg", InputKind::Image),
            ("song.mp3", InputKind::Audio),
            ("notes.txt", InputKind::Unknown),
        ];
        let file = |(name, kind): (&str, InputKind)| LocalFile {
            path: PathBuf::from(name),
            name: name.into(),
            detail: String::new(),
            kind,
            target_override: None,
        };
        let mut selection = FileSelection::default();
        selection.set_preferred_formats(["png", "mkv", "wav"].map(|id| formats::find(id.as_ref())));
        selection.append(media.map(file).into());
        assert_eq!(selection.group(Group::Image).count, 2);
        assert_eq!(selection.group(Group::Image).target.unwrap().id, "png");
        assert!(selection.set_target(Group::Image, "webp"));
        assert!(selection.set_target(Group::Video, "mp3"));
        assert!(selection.set_target(Group::Audio, "wav"));
        assert!(!selection.set_target(Group::Audio, "jpg"));
        let plan = selection.conversion_plan();
        assert_eq!(selection.ready_count(), 4);
        assert_eq!(
            plan.iter().map(|(_, target)| target.id).collect::<Vec<_>>(),
            ["mp3", "webp", "webp", "wav"]
        );

        selection.append(vec![file((
            "silent.mp4",
            InputKind::Video { audio: false },
        ))]);
        assert!(!selection.set_target(Group::Video, "mp3"));
        assert_eq!(selection.group(Group::Video).target.unwrap().id, "mkv");
        assert_eq!(selection.group(Group::Image).target.unwrap().id, "webp");
        assert_eq!(selection.group(Group::Audio).target.unwrap().id, "wav");
        assert!(selection.set_file_target(0, "mp3"));
        assert!(!selection.set_file_target(5, "mp3"));
        assert!(selection.set_file_target(1, "webp"));
        assert!(selection.set_file_target(2, "png"));
        assert!(selection.set_target(Group::Image, "avif"));
        assert_eq!(
            selection
                .conversion_plan()
                .iter()
                .map(|(_, target)| target.id)
                .collect::<Vec<_>>(),
            ["mp3", "webp", "png", "wav", "mkv"]
        );
        assert!(selection.remove(1));
        assert_eq!(selection.conversion_plan()[1].1.id, "png");
        assert!(selection.set_file_target(1, ""));
        assert_eq!(selection.conversion_plan()[1].1.id, "avif");
        selection.retain(|path| path == Path::new("notes.txt"));
        assert_eq!(selection.files().len(), 1);
        assert!(selection.conversion_plan().is_empty());
        assert_eq!(selection.ready_count(), 0);
        selection.clear();
        selection.append(vec![file(("another.jpg", InputKind::Image))]);
        assert_eq!(selection.conversion_plan()[0].1.id, "png");
    }

    #[test]
    fn a_file_is_never_offered_its_own_format() {
        let file = |name: &str, kind: InputKind| LocalFile {
            path: PathBuf::from(name),
            name: name.into(),
            detail: String::new(),
            kind,
            target_override: None,
        };
        let png = formats::find("png".as_ref()).unwrap();
        let jpg = formats::find("jpg".as_ref()).unwrap();
        let tiff = formats::find("tiff".as_ref()).unwrap();
        assert!(formats::is_own_format(png, Path::new("a.PNG")));
        assert!(formats::is_own_format(jpg, Path::new("a.jpeg")));
        assert!(formats::is_own_format(jpg, Path::new("a.jfif")));
        assert!(formats::is_own_format(tiff, Path::new("a.tif")));
        assert!(!formats::is_own_format(png, Path::new("a.jpg")));

        let mut selection = FileSelection::default();
        selection.append(vec![file("a.png", InputKind::Image)]);
        let ids = |selection: &FileSelection| {
            selection
                .group(Group::Image)
                .options
                .iter()
                .map(|format| format.id)
                .collect::<Vec<_>>()
        };
        assert!(!ids(&selection).contains(&"png"));
        assert!(ids(&selection).contains(&"jpg"));
        assert_ne!(selection.group(Group::Image).target.unwrap().id, "png");
        assert!(!selection.set_file_target(0, "png"));
        assert!(selection.set_file_target(0, "jpg"));

        selection.append(vec![file("b.jpeg", InputKind::Image)]);
        assert!(!ids(&selection).contains(&"png") && !ids(&selection).contains(&"jpg"));
        assert!(selection.set_file_target(1, "png"));
        assert!(!selection.set_file_target(1, "jpg"));
    }

    #[test]
    fn canonical_paths_deduplicate_across_batches_but_same_names_remain_distinct() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("same.png");
        std::fs::write(&first, b"one").unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let second = nested.join("same.png");
        std::fs::write(&second, b"two").unwrap();
        let mut selection = FileSelection::default();
        let batch = inspect_paths(vec![
            first.clone(),
            nested.join("..").join("same.png"),
            second,
        ]);
        assert!(batch.rejected.is_empty());
        assert_eq!(selection.append(batch.files), (2, 1));
        assert_eq!(
            selection.append(inspect_paths(vec![first.clone()]).files),
            (0, 1)
        );
        assert!(selection.remove(0));
        assert_eq!(selection.append(inspect_paths(vec![first]).files), (1, 0));
    }

    #[test]
    fn missing_files_and_folders_do_not_discard_valid_files() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("valid.mp4");
        std::fs::write(&valid, b"test").unwrap();
        let batch = inspect_paths(vec![
            dir.path().to_owned(),
            dir.path().join("missing"),
            valid,
        ]);
        assert_eq!(batch.files.len(), 1);
        assert_eq!(batch.rejected.len(), 2);
        assert_eq!(batch.files[0].detail, "MP4  ·  4 B");
    }

    #[test]
    fn unicode_empty_and_extensionless_files_are_kept_without_changing_contents() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Grüße 日本語");
        std::fs::write(&path, []).unwrap();
        let batch = inspect_paths(vec![path.clone()]);
        assert!(batch.rejected.is_empty());
        assert_eq!(batch.files[0].name, "Grüße 日本語");
        assert_eq!(batch.files[0].detail, "FILE  ·  0 B");
        assert_eq!(std::fs::read(path).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn clearing_changes_generation_and_invalid_removal_is_harmless() {
        let mut selection = FileSelection::default();
        let old_generation = selection.generation();
        assert!(!selection.remove(0));
        selection.clear();
        assert_ne!(selection.generation(), old_generation);
        assert!(selection.files().is_empty());
    }

    #[test]
    fn sizes_use_decimal_units_and_include_large_files() {
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1.0 KB");
        assert_eq!(format_size(999_999), "1.0 MB");
        assert_eq!(format_size(5_000_000_000), "5.0 GB");
    }

    #[test]
    fn windows_extended_paths_are_readable_without_changing_the_actual_path() {
        let mut file = LocalFile {
            path: PathBuf::from(r"\\?\C:\Files\photo.png"),
            name: "photo.png".into(),
            detail: String::new(),
            kind: InputKind::Unknown,
            target_override: None,
        };
        assert_eq!(file.display_path(), r"C:\Files\photo.png");
        assert!(file.path.to_string_lossy().starts_with(r"\\?\"));
        file.path = PathBuf::from(r"\\?\UNC\server\share\photo.png");
        assert_eq!(file.display_path(), r"\\server\share\photo.png");
    }
}
