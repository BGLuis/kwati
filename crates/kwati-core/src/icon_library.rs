//! The user's own icons: images copied into `icons/library/`, checked and made small on the way
//! in, because they are later decoded without limits.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::thumbnail::{generate_preview_image, parse_untrusted_svg};

/// The folder of the library inside `icons/`; not the name of a set.
pub const ICON_LIBRARY_DIR: &str = "library";
pub const MAX_ICON_INPUT_BYTES: u64 = 4 * 1024 * 1024;
/// Width and height of a stored PNG.
pub const ICON_IMAGE_PX: u32 = 256;
/// Width and height accepted from an image written into a set by hand.
pub const MAX_SET_IMAGE_PX: u32 = 512;
pub const MAX_LIBRARY_IMAGES: usize = 500;

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
const HASH_CHARS: usize = 16;
const MAX_NAME_BYTES: usize = 64;

/// `<config dir>/kwati/icons`, beside `icons.toml`.
pub fn icons_dir(icons_path: &Path) -> Option<PathBuf> {
    icons_path.parent().map(|dir| dir.join("icons"))
}

/// Characters no supported system accepts in a file name, replaced; no leading or trailing dot or
/// space; short.
pub(crate) fn safe_file_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        };
        if out.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        out.push(c);
    }
    out.trim_matches(|c| c == '.' || c == ' ').to_owned()
}

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn is_symbolic_name(path: &Path) -> bool {
    crate::icons::is_symbolic_icon_path(path)
}

/// The bytes of a regular file of at most [`MAX_ICON_INPUT_BYTES`].
fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let describe = |err: io::Error| format!("não foi possível ler o arquivo ({err})");
    // Checked before opening: opening a named pipe would block.
    if !fs::metadata(path).map_err(describe)?.is_file() {
        return Err("não é um arquivo comum".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(describe)?
        .take(MAX_ICON_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(describe)?;
    if bytes.len() as u64 > MAX_ICON_INPUT_BYTES {
        return Err("maior que 4 MiB".into());
    }
    Ok(bytes)
}

/// Whether an image of a set or of the library is small enough to be drawn as it is.
pub fn check_icon_image(path: &Path) -> Result<(), String> {
    let bytes = read_bounded(path)?;
    match extension_of(path).as_str() {
        "png" if bytes.starts_with(PNG_MAGIC) => {
            let (width, height) =
                image::ImageReader::with_format(io::Cursor::new(bytes), image::ImageFormat::Png)
                    .into_dimensions()
                    .map_err(|_| "PNG inválido".to_owned())?;
            fits(width as f32, height as f32)
        }
        "svg" => {
            let tree = parse_untrusted_svg(&bytes).map_err(|_| "SVG inválido".to_owned())?;
            // A symbolic icon is drawn at the size of the icon; another one at its own.
            if is_symbolic_name(path) {
                Ok(())
            } else {
                fits(tree.size().width(), tree.size().height())
            }
        }
        _ => Err("não é PNG nem SVG".into()),
    }
}

fn fits(width: f32, height: f32) -> Result<(), String> {
    let max = MAX_SET_IMAGE_PX as f32;
    if width <= max && height <= max {
        Ok(())
    } else {
        Err(format!("maior que {MAX_SET_IMAGE_PX} px"))
    }
}

/// `name` without the hash [`add_to_library`] put in it.
fn without_hash(stem: &str) -> &str {
    stem.rsplit_once('-')
        .filter(|(_, hash)| hash.len() == HASH_CHARS && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .map_or(stem, |(name, _)| name)
}

/// The name an image of the library had when it was added.
pub fn library_image_name(path: &Path) -> String {
    let ext = extension_of(path);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    match stem.strip_suffix("-symbolic") {
        Some(stem) => format!("{}-symbolic.{ext}", without_hash(stem)),
        None => format!("{}.{ext}", without_hash(stem)),
    }
}

fn library_files(library: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(library) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| matches!(extension_of(path).as_str(), "png" | "svg"))
        .collect()
}

/// The image files of the library by name, not yet checked.
pub fn library_candidates(library: &Path) -> Vec<PathBuf> {
    let mut files = library_files(library);
    files.sort_by_cached_key(|path| (library_image_name(path).to_lowercase(), path.clone()));
    files
}

/// The images of the library that can be drawn, by name.
pub fn list_library(library: &Path) -> Vec<PathBuf> {
    library_candidates(library)
        .into_iter()
        .filter(|path| check_icon_image(path).is_ok())
        .take(MAX_LIBRARY_IMAGES)
        .collect()
}

/// Copies the PNG or SVG `source` into `library` and returns the copy. The same image is kept
/// once; two different ones with the same name are both kept.
pub fn add_to_library(library: &Path, source: &Path) -> Result<PathBuf, String> {
    let ext = extension_of(source);
    if ext != "png" && ext != "svg" {
        return Err("não é PNG nem SVG".into());
    }
    let bytes = read_bounded(source)?;
    if ext == "png" && !bytes.starts_with(PNG_MAGIC) {
        return Err("PNG inválido".into());
    }
    let symbolic = is_symbolic_name(source);
    let image = generate_preview_image(source, ICON_IMAGE_PX)
        .map_err(|_| "imagem inválida ou complexa demais".to_owned())?;
    let (stored, suffix) = if symbolic {
        // Kept as SVG so that it takes the colour of the interface.
        (bytes, "-symbolic.svg")
    } else {
        let mut png = io::Cursor::new(Vec::new());
        image
            .write_to(&mut png, image::ImageFormat::Png)
            .map_err(|err| format!("não foi possível converter ({err})"))?;
        (png.into_inner(), ".png")
    };

    let hash: String = Sha256::digest(&stored)
        .iter()
        .take(HASH_CHARS / 2)
        .map(|b| format!("{b:02x}"))
        .collect();
    let existing = library_files(library);
    let ending = format!("-{hash}{suffix}");
    if let Some(found) = existing
        .iter()
        .find(|path| path.to_string_lossy().ends_with(&ending))
    {
        return Ok(found.clone());
    }
    if existing.len() >= MAX_LIBRARY_IMAGES {
        return Err(format!("a biblioteca já tem {MAX_LIBRARY_IMAGES} ícones"));
    }

    let stem = source.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let stem = if symbolic {
        &stem[..stem.len().saturating_sub("-symbolic".len())]
    } else {
        stem
    };
    let mut name = safe_file_name(without_hash(stem));
    if name.is_empty() {
        name = "icone".into();
    }
    let target = library.join(format!("{name}{ending}"));
    let write = || -> io::Result<()> {
        fs::create_dir_all(library)?;
        let temp = library.join(format!(".{hash}.{}.tmp", std::process::id()));
        fs::write(&temp, &stored)?;
        fs::rename(&temp, &target).inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })
    };
    write().map_err(|err| format!("não foi possível copiar ({err})"))?;
    Ok(target)
}

/// Deletes an image of `library`; a path anywhere else is refused.
pub fn remove_from_library(library: &Path, path: &Path) -> Result<(), String> {
    if path.parent() != Some(library) {
        return Err("O ícone não está na biblioteca.".into());
    }
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            Err(format!("Não foi possível remover o ícone: {err}"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct TestDir(pub(crate) PathBuf);

    impl TestDir {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "kwati_core_icon_library_{name}_{}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub(crate) fn png(&self, name: &str, size: u32, shade: u8) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            image::RgbaImage::from_pixel(size, size, image::Rgba([shade, 0, 0, 255]))
                .save_with_format(&path, image::ImageFormat::Png)
                .unwrap();
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M2 2h12v12H2z"/></svg>"#;

    #[test]
    fn images_are_copied_small_and_the_same_one_once() {
        let dir = TestDir::new("add");
        let library = dir.0.join("library");
        let big = dir.png("a/star.png", 600, 10);
        let other = dir.png("b/star.png", 8, 20);
        let first = add_to_library(&library, &big).unwrap();
        let second = add_to_library(&library, &other).unwrap();
        assert_ne!(first, second);
        assert_eq!(library_image_name(&first), "star.png");
        assert_eq!(add_to_library(&library, &big).unwrap(), first);
        // Adding a copy of the library to itself adds nothing.
        assert_eq!(add_to_library(&library, &first).unwrap(), first);
        assert_eq!(image::image_dimensions(&first).unwrap(), (256, 256));
        assert_eq!(image::image_dimensions(&second).unwrap(), (8, 8));
        assert_eq!(list_library(&library).len(), 2);

        fs::remove_file(&big).unwrap();
        assert!(first.is_file());
        remove_from_library(&library, &first).unwrap();
        assert!(!first.exists());
        assert!(remove_from_library(&library, &other).is_err());
        assert!(other.exists());
    }

    #[test]
    fn svgs_become_pngs_except_symbolic_ones() {
        let dir = TestDir::new("svg");
        let library = dir.0.join("library");
        let plain = dir.0.join("shape.svg");
        let symbolic = dir.0.join("shape-symbolic.svg");
        fs::write(&plain, SVG).unwrap();
        fs::write(&symbolic, SVG).unwrap();
        let plain = add_to_library(&library, &plain).unwrap();
        assert_eq!(extension_of(&plain), "png");
        assert_eq!(image::image_dimensions(&plain).unwrap(), (256, 256));
        let symbolic = add_to_library(&library, &symbolic).unwrap();
        assert!(is_symbolic_name(&symbolic), "{symbolic:?}");
        assert_eq!(library_image_name(&symbolic), "shape-symbolic.svg");
        assert_eq!(fs::read_to_string(&symbolic).unwrap(), SVG);
        assert_eq!(add_to_library(&library, &symbolic).unwrap(), symbolic);
    }

    #[test]
    fn other_files_are_refused() {
        let dir = TestDir::new("refused");
        let library = dir.0.join("library");
        for (name, content) in [
            ("notes.txt", b"x".to_vec()),
            ("fake.png", b"GIF89a".to_vec()),
            ("broken.svg", b"<svg".to_vec()),
            ("huge.png", vec![0; MAX_ICON_INPUT_BYTES as usize + 1]),
        ] {
            let path = dir.0.join(name);
            fs::write(&path, content).unwrap();
            assert!(add_to_library(&library, &path).is_err(), "{name}");
        }
        assert!(add_to_library(&library, &dir.0.join("absent.png")).is_err());
        assert!(add_to_library(&library, &dir.0).is_err());
        assert!(list_library(&library).is_empty());
        assert!(check_icon_image(&dir.png("wide.png", 513, 0)).is_err());
    }
}
