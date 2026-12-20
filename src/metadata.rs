use crate::conversion::{ConversionError, publish};
use crate::settings::{OutputDirectories, Settings};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use tempfile::{NamedTempFile, TempDir};

pub(crate) const INPUT_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "jfif", "png", "webp", "gif", "tif", "tiff", "heic", "heif", "avif",
];
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
type Dictionary = HashSet<(String, String, String, String)>;
type Fields = BTreeMap<String, Field>;

static WRITABLE: OnceLock<Dictionary> = OnceLock::new();

pub(crate) struct Field {
    pub(crate) label: String,
    pub(crate) group: String,
    pub(crate) value: String,
    removable: bool,
    pub(crate) selected: bool,
    selector: String,
}

impl Field {
    pub(crate) fn selectable(&self) -> bool {
        let name = self.selector.rsplit(':').next().unwrap_or_default();
        // Some writable tags still describe how the image is sized, encoded or rendered.
        self.removable
            && !self.group.starts_with("ICC")
            && !matches!(
                name,
                "ImageWidth"
                    | "ImageHeight"
                    | "ImageLength"
                    | "ExifImageWidth"
                    | "ExifImageHeight"
                    | "PixelXDimension"
                    | "PixelYDimension"
                    | "PixelUnits"
                    | "PixelsPerUnitX"
                    | "PixelsPerUnitY"
                    | "XResolution"
                    | "YResolution"
                    | "ResolutionUnit"
                    | "Orientation"
                    | "CustomRendered"
                    | "RenderingIntent"
                    | "SRGBRendering"
                    | "PhotometricInterpretation"
                    | "PlanarConfiguration"
                    | "Compression"
                    | "CompressionMethod"
                    | "CompressedBitsPerPixel"
                    | "Quality"
                    | "JPEGQuality"
                    | "JPEG_Quality"
                    | "PhotoshopQuality"
                    | "ImageQuality"
                    | "BitDepth"
                    | "BitsPerSample"
                    | "SamplesPerPixel"
                    | "ColorSpace"
                    | "ColorType"
                    | "ColorMode"
                    | "ColorComponents"
                    | "ColorPrimaries"
                    | "ColorTransform"
                    | "BackgroundColor"
                    | "ColorProfile"
                    | "ICCProfile"
                    | "ICC_Profile"
                    | "ProfileName"
                    | "Gamma"
                    | "WhiteBalance"
                    | "YCbCrPositioning"
                    | "YCbCrSubSampling"
                    | "YCbCrCoefficients"
            )
    }
}

pub(crate) struct Source {
    input: PathBuf,
    snapshot: TempDir,
    engine: PathBuf,
    extension: &'static str,
    pub(crate) fields: Vec<Field>,
}

impl Source {
    pub(crate) fn load(path: &Path) -> Result<Self> {
        let current = std::env::current_exe()?;
        let engine = current
            .parent()
            .ok_or("Could not locate FilEx.")?
            .join("tools/exiftool/exiftool.exe");
        Self::open(path, engine)
    }

    fn open(path: &Path, engine: PathBuf) -> Result<Self> {
        if !engine.is_file() {
            return Err("ExifTool is missing. Keep the tools folder beside FilEx.exe.".into());
        }
        let input = path.canonicalize()?;
        if !input.is_file() {
            return Err("Choose an image file.".into());
        }
        let snapshot = tempfile::tempdir()?;
        std::io::copy(
            &mut File::open(&input)?,
            &mut File::create(snapshot.path().join("input"))?,
        )?;
        let tags = read(&engine, snapshot.path(), "input")?;
        let extension = match tags
            .get("File:FileTypeExtension")
            .and_then(value)
            .and_then(Value::as_str)
        {
            Some("jpg") => "jpg",
            Some("png") => "png",
            Some("webp") => "webp",
            Some("gif") => "gif",
            Some("tif" | "tiff") => "tiff",
            Some("heic") => "heic",
            Some("heif") => "heif",
            Some("avif") => "avif",
            _ => {
                return Err(
                    "Choose a JPEG, PNG, WebP, GIF, TIFF, HEIC, HEIF or AVIF image.".into(),
                );
            }
        };
        let fields = parse_fields(&tags, writable_tags(&engine, snapshot.path())?)
            .into_values()
            .collect();
        Ok(Self {
            input,
            snapshot,
            engine,
            extension,
            fields,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.input
    }

    pub(crate) fn name(&self) -> String {
        self.input
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }

    pub(crate) fn save_copy(&self, settings: Settings) -> Result<PathBuf> {
        let chosen: Vec<_> = self
            .fields
            .iter()
            .filter(|field| field.selectable() && field.selected)
            .collect();
        if chosen.is_empty() {
            return Err("Select metadata fields to remove.".into());
        }
        let edit = tempfile::tempdir()?;
        let name = format!("image.{}", self.extension);
        let image = edit.path().join(&name);
        std::io::copy(
            &mut File::open(self.snapshot.path().join("input"))?,
            &mut File::create(&image)?,
        )?;
        // Use an argument file to support large selections on Windows.
        let args = chosen
            .iter()
            .map(|field| format!("-{}=", field.selector))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(edit.path().join("remove.args"), args)?;
        run(
            &self.engine,
            edit.path(),
            &["-overwrite_original", "-@", "remove.args", "--", &name],
        )?;
        let result = read(&self.engine, edit.path(), &name)?;
        let result = parse_fields(&result, writable_tags(&self.engine, edit.path())?);
        if let Some(field) = chosen
            .iter()
            .find(|field| result.contains_key(&field.selector))
        {
            return Err(format!("{} could not be removed from this image.", field.label).into());
        }
        if let Some(field) = self
            .fields
            .iter()
            .filter(|field| field.removable && !field.selected)
            .find(|field| {
                result
                    .get(&field.selector)
                    .is_none_or(|value| value.value != field.value)
            })
        {
            return Err(
                format!("Removing the selection would also change {}.", field.label).into(),
            );
        }

        let collision = settings.collision;
        let stem = settings.image_stem(
            self.input
                .file_stem()
                .unwrap_or_else(|| OsStr::new("Image")),
        );
        let directory = OutputDirectories::new(settings).for_input(&self.input)?;
        fs::create_dir_all(&directory)?;
        let mut output = NamedTempFile::new_in(&directory)?;
        std::io::copy(&mut File::open(image)?, output.as_file_mut())?;
        output.as_file().sync_all()?;
        let extension = self
            .input
            .extension()
            .and_then(OsStr::to_str)
            .filter(|ext| {
                ext.eq_ignore_ascii_case(self.extension)
                    || self.extension == "jpg"
                        && ["jpeg", "jfif"]
                            .iter()
                            .any(|name| ext.eq_ignore_ascii_case(name))
                    || self.extension == "tiff" && ext.eq_ignore_ascii_case("tif")
            })
            .unwrap_or(self.extension);
        publish(output, &directory, &stem, extension, collision).map_err(|error| match error {
            ConversionError::Skipped => "A cleaned copy with this name already exists.".into(),
            ConversionError::Cancelled => "Saving cancelled.".into(),
            ConversionError::Failed(error) => error.into(),
        })
    }
}

fn run(engine: &Path, directory: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
    let mut command = Command::new(engine);
    command
        .current_dir(directory)
        .args(["-config", "", "-charset", "UTF8"])
        .args(arguments)
        .stdin(Stdio::null())
        .env("LC_ALL", "C");
    for key in ["PERL5OPT", "PERL5LIB", "PERLLIB"] {
        command.env_remove(key);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let result = command.output()?;
    if !result.status.success() {
        let error = String::from_utf8_lossy(&result.stderr);
        let summary = error
            .lines()
            .find(|line| line.starts_with("Error"))
            .unwrap_or("ExifTool could not process this image.");
        return Err(summary.chars().take(240).collect::<String>().into());
    }
    Ok(result.stdout)
}

fn read(engine: &Path, directory: &Path, image: &str) -> Result<Map<String, Value>> {
    let output = run(
        engine,
        directory,
        &["-j", "-l", "-a", "-G0:1:4", "-t", "-e", "-u", "--", image],
    )?;
    let mut rows: Vec<Map<String, Value>> = serde_json::from_slice(&output)?;
    let row = rows.pop().ok_or("ExifTool found no image.")?;
    if let Some(error) = row
        .get("ExifTool:Error")
        .and_then(value)
        .and_then(Value::as_str)
    {
        return Err(error.chars().take(240).collect::<String>().into());
    }
    Ok(row)
}

fn writable_tags(engine: &Path, directory: &Path) -> Result<&'static Dictionary> {
    if let Some(existing) = WRITABLE.get() {
        return Ok(existing);
    }
    let xml = run(engine, directory, &["-listx", "-s", "-f"])?;
    let definitions = parse_dictionary(std::str::from_utf8(&xml)?)?;
    Ok(WRITABLE.get_or_init(|| definitions))
}

fn parse_dictionary(xml: &str) -> Result<Dictionary> {
    let document = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )?;
    let mut writable = Dictionary::new();
    for table in document
        .root_element()
        .children()
        .filter(|node| node.has_tag_name("table"))
    {
        let Some(table_name) = table.attribute("name") else {
            continue;
        };
        for tag in table.children().filter(|node| node.has_tag_name("tag")) {
            let flags = tag.attribute("flags").unwrap_or_default();
            if tag.attribute("writable") != Some("true")
                || flags
                    .split(',')
                    .any(|flag| matches!(flag, "Mandatory" | "Permanent" | "Protected"))
            {
                continue;
            }
            if let (Some(id), Some(name)) = (tag.attribute("id"), tag.attribute("name")) {
                writable.insert((
                    table_name.into(),
                    id.into(),
                    name.into(),
                    tag.attribute("index").unwrap_or_default().into(),
                ));
            }
        }
    }
    Ok(writable)
}

fn value(entry: &Value) -> Option<&Value> {
    entry.get("val")
}

fn tag_atom(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn display(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Array(values) => values.iter().map(display).collect::<Vec<_>>().join(" · "),
        value => value.to_string(),
    }
}

fn parse_fields(tags: &Map<String, Value>, writable: &Dictionary) -> Fields {
    let mut fields = Fields::new();
    for (key, entry) in tags {
        let Some((path, name)) = key.rsplit_once(':') else {
            continue;
        };
        let mut groups = path.split(':');
        let family = groups.next().expect("path has at least one group");
        if matches!(family, "File" | "ExifTool" | "Composite") && name != "Comment" {
            continue;
        }
        let group = groups
            .next()
            .filter(|group| !group.starts_with("Copy"))
            .unwrap_or(family);
        let Some(content) = value(entry) else {
            continue;
        };
        let (Some(table), Some(id)) = (entry.get("table").and_then(Value::as_str), entry.get("id"))
        else {
            continue;
        };
        let id = display(id);
        let index = entry.get("index").map_or_else(String::new, display);
        let lookup =
            |tag: &str| writable.contains(&(table.into(), id.clone(), tag.into(), index.clone()));
        // XMP language variants share the definition of the language-neutral tag.
        let writable_tag = lookup(name)
            || family == "XMP" && name.split_once('-').is_some_and(|(base, _)| lookup(base));
        let removable = tag_atom(group) && tag_atom(name) && writable_tag;
        let selector = format!("1{group}:{name}");
        let content = display(content);
        if let Some(existing) = fields.get_mut(&selector) {
            existing.value.push_str(" · ");
            existing.value.push_str(&content);
            existing.removable &= removable;
        } else {
            let label = entry.get("desc").and_then(Value::as_str).unwrap_or(name);
            fields.insert(
                selector.clone(),
                Field {
                    label: label.into(),
                    group: group.into(),
                    value: content,
                    removable,
                    selected: false,
                    selector,
                },
            );
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage};

    #[test]
    fn image_settings_and_read_only_fields_are_not_selectable() {
        for (group, tag, removable, selectable) in [
            ("IFD0", "Artist", true, true),
            ("GPS", "GPSLatitude", true, true),
            ("GPS", "GPSVersionID", false, false),
            ("PNG", "PixelsPerUnitX", true, false),
            ("PNG", "PixelsPerUnitY", true, false),
            ("PNG", "PixelUnits", true, false),
            ("PNG", "SRGBRendering", true, false),
            ("Photoshop", "PhotoshopQuality", true, false),
            ("ExifIFD", "ColorSpace", true, false),
            ("ICC-header", "ProfileDescription", true, false),
        ] {
            let field = Field {
                label: tag.into(),
                group: group.into(),
                value: String::new(),
                removable,
                selected: false,
                selector: format!("1{group}:{tag}"),
            };
            assert_eq!(field.selectable(), selectable, "{tag}");
        }
    }

    #[test]
    #[ignore = "runs the bundled Windows ExifTool outside the AppContainer DLL policy"]
    fn removes_only_selected_image_metadata_and_keeps_pixels() {
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("tools/exiftool/exiftool.exe");
        let directory = tempfile::tempdir().unwrap();
        let pixels = RgbImage::from_fn(24, 16, |x, y| Rgb([x as u8 * 8, y as u8 * 12, 72]));
        for (name, format, assignments, removed, kept) in [
            (
                "fixture.jpg",
                ImageFormat::Jpeg,
                &[
                    "-IFD0:Artist=Photographer",
                    "-IFD0:Model=Test camera",
                    "-IFD0:Orientation#=1",
                    "-ExifIFD:ColorSpace#=1",
                    "-XMP-dc:Creator=Other author",
                    "-GPSLatitude=42.5",
                    "-GPSLongitude=11.5",
                ][..],
                &["1IFD0:Artist", "1GPS:GPSLatitude"][..],
                &[
                    "1IFD0:Model",
                    "1XMP-dc:Creator",
                    "1GPS:GPSLongitude",
                    "1IFD0:Orientation",
                    "1ExifIFD:ColorSpace",
                ][..],
            ),
            (
                "fixture.png",
                ImageFormat::Png,
                &[
                    "-PNG:Author=Photographer",
                    "-PNG:Description=Keep description",
                ][..],
                &["1PNG:Author"][..],
                &["1PNG:Description"][..],
            ),
            (
                "fixture.webp",
                ImageFormat::WebP,
                &["-XMP-dc:Creator=Photographer", "-XMP-dc:Title=Keep title"][..],
                &["1XMP-dc:Creator"][..],
                &["1XMP-dc:Title"][..],
            ),
        ] {
            let file = directory.path().join(name);
            pixels.save_with_format(&file, format).unwrap();
            let mut command = vec!["-overwrite_original"];
            command.extend(assignments);
            command.extend(["--", name]);
            run(&engine, directory.path(), &command).unwrap();
            let original = fs::read(&file).unwrap();
            let original_pixels = image::open(&file).unwrap().to_rgba8();
            let mut source = Source::open(&file, engine.clone()).unwrap();
            for selector in removed {
                let field = source
                    .fields
                    .iter_mut()
                    .find(|field| field.selector == *selector)
                    .unwrap_or_else(|| panic!("missing {selector} in {name}"));
                assert!(
                    field.selectable(),
                    "{} in {name} should be removable",
                    field.label
                );
                field.selected = true;
            }
            let saved = source
                .save_copy(Settings::default())
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            let scan = read(
                &engine,
                saved.parent().unwrap(),
                saved.file_name().unwrap().to_str().unwrap(),
            )
            .unwrap();
            let fields = parse_fields(&scan, WRITABLE.get().unwrap());
            for selector in removed {
                assert!(
                    !fields.contains_key(*selector),
                    "{selector} remained in {name}"
                );
            }
            for selector in kept {
                assert!(
                    fields.contains_key(*selector),
                    "{selector} was lost from {name}"
                );
            }
            assert_ne!(saved, file);
            assert_eq!(image::open(saved).unwrap().to_rgba8(), original_pixels);
            assert_eq!(fs::read(file).unwrap(), original);
        }
    }
}
