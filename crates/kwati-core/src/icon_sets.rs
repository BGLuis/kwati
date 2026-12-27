//! Icon sets: a folder `icons/<id>/` with a `set.toml` and, optionally, its images. They replace
//! the presets of `icons.toml`, which [`convert_presets`] turns into sets.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

use crate::icon_library::{check_icon_image, icons_dir, safe_file_name, ICON_LIBRARY_DIR};
use crate::icons::IconPreferences;
use crate::settings::write_atomic;
use crate::themes::is_plain_theme_id;

pub const ICON_SET_FILE: &str = "set.toml";
pub const ICON_SET_VERSION: i64 = 1;
pub const MAX_ICON_SET_FILE_BYTES: u64 = 64 * 1024;
/// Converted presets are listed beyond it.
pub const MAX_LISTED_ICON_SETS: usize = 100;
const MAX_SET_WARNINGS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconSet {
    pub name: Option<String>,
    /// Image paths are absolute.
    pub prefs: IconPreferences,
    /// The preset this set was converted from.
    pub preset: Option<String>,
    /// What was ignored, in the language of the interface.
    pub warnings: Vec<String>,
    /// The images written with a path inside the folder, which [`Self::unchecked_images`] gives.
    in_folder: Vec<PathBuf>,
}

impl IconSet {
    /// The images of the set's folder, which [`check_icon_image`] has to pass before they are
    /// drawn. Each check decodes a file.
    pub fn unchecked_images(&self) -> &[PathBuf] {
        &self.in_folder
    }

    /// Drops the choices that draw one of `failed`, with why, and says so in the warnings.
    pub fn refuse_images(&mut self, failed: &BTreeMap<PathBuf, String>) {
        let folder = |path: &Path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        for (path, why) in failed {
            self.warnings
                .push(format!("Imagem {} ignorada: {why}.", folder(path)));
        }
        self.prefs
            .map_images(|path| (!failed.contains_key(path)).then(|| path.to_path_buf()));
        self.warnings.truncate(MAX_SET_WARNINGS);
    }
}

/// One set of the folder, or why it cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconSetEntry {
    pub id: String,
    pub file: Result<IconSet, String>,
}

impl IconSetEntry {
    /// The name in the file, or the id when there is none.
    pub fn name(&self) -> &str {
        self.file
            .as_ref()
            .ok()
            .and_then(|set| set.name.as_deref())
            .unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IconSetList {
    pub sets: Vec<IconSetEntry>,
    pub has_more: bool,
}

fn read_set_table(path: &Path) -> Result<Table, String> {
    let describe = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound => "Conjunto não encontrado.".to_owned(),
        _ => format!("Não foi possível ler o conjunto: {err}"),
    };
    // Checked before opening: opening a named pipe would block.
    if !fs::metadata(path).map_err(describe)?.is_file() {
        return Err("set.toml não é um arquivo comum.".into());
    }
    let mut text = String::new();
    fs::File::open(path)
        .map_err(describe)?
        .take(MAX_ICON_SET_FILE_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(describe)?;
    if text.len() as u64 > MAX_ICON_SET_FILE_BYTES {
        return Err("set.toml é maior que 64 KiB.".into());
    }
    text.parse()
        .map_err(|err: toml::de::Error| format!("TOML inválido: {}", err.message()))
}

fn stays_inside(path: &Path) -> bool {
    path.components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
}

fn parse_set(folder: &Path, table: &Table) -> Result<IconSet, String> {
    let mut warnings = Vec::new();
    if let Some(Value::Integer(version)) = table.get("version") {
        if *version > ICON_SET_VERSION {
            warnings.push(format!("Versão {version} mais nova que a suportada."));
        }
    }
    let text = |key: &str| table.get(key).and_then(Value::as_str);
    let name = text("name")
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    let preset = text("preset").map(str::to_owned);
    let mut prefs = IconPreferences::from_toml_table(table)
        .map_err(|err| format!("Conjunto inválido: {err}"))?;
    let mut in_folder = Vec::new();
    prefs.map_images(|path| {
        // Absolute paths are those of converted presets, drawn as they were.
        if path.is_absolute() {
            return Some(path.to_path_buf());
        }
        if !stays_inside(path) {
            let shown = path.display();
            warnings.push(format!("Imagem fora do conjunto ignorada: {shown}."));
            return None;
        }
        let full = folder.join(path);
        in_folder.push(full.clone());
        Some(full)
    });
    in_folder.sort();
    in_folder.dedup();
    warnings.truncate(MAX_SET_WARNINGS);
    Ok(IconSet {
        name,
        prefs,
        preset,
        warnings,
        in_folder,
    })
}

fn is_set_id(id: &str) -> bool {
    is_plain_theme_id(id) && !id.eq_ignore_ascii_case(ICON_LIBRARY_DIR)
}

/// Reads the set `id` of the `icons` folder `dir` and checks its images, which decodes them.
pub fn load_icon_set(dir: &Path, id: &str) -> IconSetEntry {
    let mut entry = read_icon_set(dir, id);
    if let Ok(set) = &mut entry.file {
        let failed = set
            .unchecked_images()
            .iter()
            .filter_map(|path| Some((path.clone(), check_icon_image(path).err()?)))
            .collect();
        set.refuse_images(&failed);
    }
    entry
}

/// [`load_icon_set`] without the check of the images: it reads `set.toml` and nothing else.
pub fn read_icon_set(dir: &Path, id: &str) -> IconSetEntry {
    let file = if is_set_id(id) {
        let folder = dir.join(id);
        read_set_table(&folder.join(ICON_SET_FILE)).and_then(|table| parse_set(&folder, &table))
    } else {
        Err("Nome de conjunto inválido.".into())
    };
    IconSetEntry {
        id: id.to_owned(),
        file,
    }
}

/// The folders of `dir` that have a `set.toml`, by id.
pub fn icon_set_ids(dir: &Path) -> Vec<String> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = read
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|id| is_set_id(id) && dir.join(id).join(ICON_SET_FILE).exists())
        .collect();
    ids.sort_unstable();
    ids
}

/// The sets of `dir`, as [`limit_icon_sets`] lists them.
pub fn list_icon_sets(dir: &Path) -> IconSetList {
    limit_icon_sets(
        icon_set_ids(dir)
            .iter()
            .map(|id| load_icon_set(dir, id))
            .collect(),
    )
}

/// Every converted preset, and other sets up to [`MAX_LISTED_ICON_SETS`].
pub fn limit_icon_sets(entries: Vec<IconSetEntry>) -> IconSetList {
    let converted =
        |entry: &IconSetEntry| entry.file.as_ref().is_ok_and(|set| set.preset.is_some());
    let mut room =
        MAX_LISTED_ICON_SETS.saturating_sub(entries.iter().filter(|e| converted(e)).count());
    let mut list = IconSetList::default();
    for entry in entries {
        if converted(&entry) {
            list.sets.push(entry);
        } else if room > 0 {
            room -= 1;
            list.sets.push(entry);
        } else {
            list.has_more = true;
        }
    }
    list
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let stem = stem.to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit()))
}

fn is_empty_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
        && fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

/// A folder name for the set `name` that no other entry of `dir` has, whatever the case of its
/// letters. An empty folder, as an interrupted write leaves, is free. `own` may keep its name.
fn free_set_id(dir: &Path, name: &str, own: Option<&str>) -> String {
    let mut base = safe_file_name(name);
    if base.is_empty() {
        base = "conjunto".into();
    } else if is_windows_reserved(&base) || base.eq_ignore_ascii_case(ICON_LIBRARY_DIR) {
        base = format!("_{base}");
    }
    let taken: HashSet<String> = fs::read_dir(dir)
        .map(|read| {
            read.filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .filter(|id| Some(id.as_str()) != own && !is_empty_folder(&dir.join(id)))
                .map(|id| id.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    std::iter::once(base.clone())
        .chain((2..).map(|n| format!("{base}-{n}")))
        .find(|id| !taken.contains(&id.to_lowercase()))
        .expect("the numbers do not run out")
}

fn set_text(name: &str, preset: Option<&str>, prefs: &IconPreferences) -> Result<String, String> {
    let mut table = prefs.to_toml_table();
    table.insert("version".into(), Value::Integer(ICON_SET_VERSION));
    table.insert("name".into(), Value::String(name.to_owned()));
    if let Some(preset) = preset {
        table.insert("preset".into(), Value::String(preset.to_owned()));
    }
    let text = toml::to_string(&table).map_err(|err| format!("Conjunto inválido: {err}"))?;
    if text.len() as u64 > MAX_ICON_SET_FILE_BYTES {
        return Err(format!("O conjunto \"{name}\" passaria de 64 KiB."));
    }
    Ok(text)
}

fn write_set(folder: &Path, text: &str) -> io::Result<()> {
    match fs::create_dir(folder) {
        Err(_) if is_empty_folder(folder) => {}
        other => other?,
    }
    write_atomic(&folder.join(ICON_SET_FILE), text, || Ok(()))
}

/// Relative paths were resolved against the folder Kwatí was started in; a set would read them
/// against its own.
fn with_absolute_images(prefs: &IconPreferences) -> IconPreferences {
    let mut prefs = prefs.clone();
    prefs.fallback = None;
    prefs.map_images(|path| Some(std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())));
    prefs
}

fn name_in_use(dir: &Path, name: &str, own: Option<&str>) -> bool {
    let name = name.to_lowercase();
    icon_set_ids(dir)
        .iter()
        .filter(|id| Some(id.as_str()) != own)
        .any(|id| read_icon_set(dir, id).name().to_lowercase() == name)
}

fn set_name(name: &str) -> Result<&str, String> {
    Some(name.trim())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "O nome do conjunto não pode ficar vazio.".into())
}

/// Writes `prefs` as a new set, copying the images of the library into its folder. Returns its id.
pub fn save_icon_set(dir: &Path, name: &str, prefs: &IconPreferences) -> Result<String, String> {
    let name = set_name(name)?;
    if name_in_use(dir, name, None) {
        return Err(format!("Já existe um conjunto chamado \"{name}\"."));
    }
    if icon_set_ids(dir).len() >= MAX_LISTED_ICON_SETS {
        return Err(format!("Já há {MAX_LISTED_ICON_SETS} conjuntos."));
    }
    let library = dir.join(ICON_LIBRARY_DIR);
    let mut prefs = with_absolute_images(prefs);
    let mut copies = Vec::new();
    prefs.map_images(|path| match path.file_name() {
        Some(file) if path.parent() == Some(library.as_path()) && path.is_file() => {
            copies.push((path.to_path_buf(), file.to_owned()));
            Some(PathBuf::from(file))
        }
        _ => Some(path.to_path_buf()),
    });
    let text = set_text(name, None, &prefs)?;
    let id = free_set_id(dir, name, None);
    let folder = dir.join(&id);
    let write = || -> io::Result<()> {
        fs::create_dir_all(dir)?;
        write_set(&folder, &text)?;
        for (from, file) in &copies {
            fs::copy(from, folder.join(file))?;
        }
        Ok(())
    };
    if let Err(err) = write() {
        // Only what was written here: the folder was new or empty.
        let _ = fs::remove_dir_all(&folder);
        return Err(format!("Não foi possível salvar o conjunto: {err}"));
    }
    Ok(id)
}

/// Renames a set and its folder. Returns the new id.
pub fn rename_icon_set(dir: &Path, id: &str, new_name: &str) -> Result<String, String> {
    let name = set_name(new_name)?;
    if !is_set_id(id) {
        return Err("Nome de conjunto inválido.".into());
    }
    let mut table = read_set_table(&dir.join(id).join(ICON_SET_FILE))?;
    if name_in_use(dir, name, Some(id)) {
        return Err(format!("Já existe um conjunto chamado \"{name}\"."));
    }
    let new_id = free_set_id(dir, name, Some(id));
    let failed = |err: io::Error| format!("Não foi possível renomear o conjunto: {err}");
    if new_id != id {
        fs::rename(dir.join(id), dir.join(&new_id)).map_err(failed)?;
    }
    table.insert("name".into(), Value::String(name.to_owned()));
    let text = toml::to_string(&table).map_err(|err| format!("Conjunto inválido: {err}"))?;
    write_atomic(&dir.join(&new_id).join(ICON_SET_FILE), &text, || Ok(())).map_err(failed)?;
    Ok(new_id)
}

/// Deletes the folder of a set; of a linked one, only the link.
pub fn delete_icon_set(dir: &Path, id: &str) -> Result<(), String> {
    let folder = dir.join(id);
    if !is_set_id(id) || !folder.join(ICON_SET_FILE).exists() {
        return Err("Conjunto não encontrado.".into());
    }
    let removed = match fs::symlink_metadata(&folder) {
        Ok(meta) if meta.file_type().is_symlink() => fs::remove_file(&folder),
        _ => fs::remove_dir_all(&folder),
    };
    removed.map_err(|err| format!("Não foi possível excluir o conjunto: {err}"))
}

/// Copies `icons.toml` to the first of `icons.toml.bak`, `.bak.1`, … that is free or already has
/// the same content.
fn back_up(path: &Path) -> io::Result<()> {
    let content = fs::read(path)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    for n in 0..1000 {
        let suffix = if n == 0 {
            "bak".to_owned()
        } else {
            format!("bak.{n}")
        };
        let target = path.with_file_name(format!("{name}.{suffix}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                file.write_all(&content)?;
                return file.sync_all();
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if fs::read(&target).is_ok_and(|old| old == content) {
                    return Ok(());
                }
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other("no free name for the backup"))
}

/// Writes each preset of the `icons.toml` at `icons_path` as a set, after backing that file up.
/// Nothing is removed here: the caller drops the presets only on `Ok`. Running it again, after an
/// interruption, writes only what is missing.
pub fn convert_presets(
    icons_path: &Path,
    presets: &BTreeMap<String, IconPreferences>,
) -> Result<(), String> {
    if presets.is_empty() {
        return Ok(());
    }
    let failed = |err: io::Error| format!("Não foi possível converter os presets: {err}");
    let dir = icons_dir(icons_path).ok_or("Sem pasta de configuração.")?;
    back_up(icons_path).map_err(failed)?;
    fs::create_dir_all(&dir).map_err(failed)?;
    let mut converted: Vec<IconSet> = icon_set_ids(&dir)
        .iter()
        .filter_map(|id| read_icon_set(&dir, id).file.ok())
        .filter(|set| set.preset.is_some())
        .collect();
    for (name, prefs) in presets {
        let prefs = with_absolute_images(prefs);
        let done = converted
            .iter()
            .position(|set| set.preset.as_deref() == Some(name.as_str()) && set.prefs == prefs);
        if let Some(done) = done {
            converted.swap_remove(done);
            continue;
        }
        let text = set_text(name, Some(name), &prefs)?;
        let folder = dir.join(free_set_id(&dir, name, None));
        write_set(&folder, &text).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::icon_library::add_to_library;
    use crate::icon_library::tests::TestDir;
    use crate::icons::{IconConfig, IconSource};

    fn image(path: &Path) -> IconSource {
        IconSource::Image(path.to_path_buf())
    }

    fn with_type(source: IconSource) -> IconPreferences {
        let mut prefs = IconPreferences::default();
        prefs.set_type_override("file-pdf", Some(source));
        prefs
    }

    fn config(dir: &TestDir, text: &str) -> (PathBuf, IconConfig) {
        let path = dir.0.join("icons.toml");
        fs::write(&path, text).unwrap();
        let config = IconConfig::load_from(&path).unwrap();
        (path, config)
    }

    fn sets(dir: &TestDir) -> Vec<IconSetEntry> {
        list_icon_sets(&dir.0.join("icons")).sets
    }

    #[test]
    fn unusable_preset_names_get_safe_folders_and_keep_their_names() {
        let dir = TestDir::new("names");
        let names = [
            "a/b", "..", "library", "Library", "CON", "com1.x", "Mine", "mine", "a_b", "",
        ];
        let text: String = names
            .iter()
            .map(|name| format!("[presets.\"{name}\"]\nbase = \"built-in\"\n"))
            .collect();
        let (path, config) = config(&dir, &text);
        convert_presets(&path, &config.presets).unwrap();

        let sets = sets(&dir);
        assert_eq!(sets.len(), names.len());
        let mut kept: Vec<_> = sets
            .iter()
            .map(|set| set.file.as_ref().unwrap().preset.clone().unwrap())
            .collect();
        kept.sort();
        let mut expected: Vec<_> = names.iter().map(|n| n.to_string()).collect();
        expected.sort();
        assert_eq!(kept, expected);
        let ids: HashSet<_> = sets.iter().map(|set| set.id.to_lowercase()).collect();
        assert_eq!(ids.len(), names.len());
        for set in &sets {
            assert!(
                !is_windows_reserved(&set.id) && is_set_id(&set.id),
                "{}",
                set.id
            );
        }
        assert!(sets.iter().any(|set| set.name() == "a/b"));
        assert!(!dir.0.join("icons/library").exists());
    }

    #[test]
    fn no_backup_or_set_folder_is_overwritten() {
        let dir = TestDir::new("no_overwrite");
        let (path, config) = config(&dir, "[presets.Mine]\nbase = \"built-in\"\n");
        fs::write(dir.0.join("icons.toml.bak"), "old").unwrap();
        fs::create_dir_all(dir.0.join("icons/mine")).unwrap();
        fs::write(dir.0.join("icons/mine/keep.txt"), "kept").unwrap();
        convert_presets(&path, &config.presets).unwrap();

        assert_eq!(
            fs::read_to_string(dir.0.join("icons.toml.bak")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read(dir.0.join("icons.toml.bak.1")).unwrap(),
            fs::read(&path).unwrap()
        );
        assert_eq!(
            fs::read_to_string(dir.0.join("icons/mine/keep.txt")).unwrap(),
            "kept"
        );
        assert!(!dir.0.join("icons/mine/set.toml").exists());
        assert_eq!(sets(&dir)[0].id, "Mine-2");
    }

    #[test]
    fn a_conversion_stopped_halfway_runs_again_without_duplicates() {
        let dir = TestDir::new("halfway");
        let (path, config) = config(
            &dir,
            "[presets.a]\nbase = \"built-in\"\n[presets.b]\nbase = \"theme:B\"\n",
        );
        // Stopped after the first set, with an empty folder for the second.
        let mut first = config.presets.clone();
        first.remove("b");
        convert_presets(&path, &first).unwrap();
        fs::create_dir(dir.0.join("icons/b")).unwrap();

        convert_presets(&path, &config.presets).unwrap();
        convert_presets(&path, &config.presets).unwrap();
        let ids: Vec<_> = sets(&dir).into_iter().map(|set| set.id).collect();
        assert_eq!(ids, ["a", "b"]);
        assert!(!dir.0.join("icons.toml.bak.1").exists());
    }

    #[test]
    fn a_failed_conversion_reports_it_and_keeps_the_file() {
        let dir = TestDir::new("failed");
        let text = "[presets.a]\nbase = \"built-in\"\n";
        let (path, config) = config(&dir, text);
        fs::write(dir.0.join("icons"), "in the way").unwrap();
        assert!(convert_presets(&path, &config.presets).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_relative_image_of_a_preset_stays_the_same_file() {
        let dir = TestDir::new("relative");
        let (path, config) = config(
            &dir,
            "[presets.a.types]\nfile-pdf = { image = \"pics/pdf.png\" }\n",
        );
        convert_presets(&path, &config.presets).unwrap();
        let set = sets(&dir).remove(0).file.unwrap();
        let expected = std::env::current_dir().unwrap().join("pics/pdf.png");
        assert_eq!(set.prefs.effective_source("file-pdf"), &image(&expected));
        assert!(set.warnings.is_empty());
    }

    #[test]
    fn the_list_limit_never_hides_a_converted_preset() {
        let dir = TestDir::new("limit");
        let text: String = (0..MAX_LISTED_ICON_SETS + 5)
            .map(|i| format!("[presets.p{i:03}]\nbase = \"built-in\"\n"))
            .collect();
        let (path, config) = config(&dir, &text);
        for name in ["a-mine", "z-mine"] {
            let folder = dir.0.join("icons").join(name);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join(ICON_SET_FILE), "").unwrap();
        }
        convert_presets(&path, &config.presets).unwrap();
        let list = list_icon_sets(&dir.0.join("icons"));
        assert_eq!(list.sets.len(), MAX_LISTED_ICON_SETS + 5);
        assert!(list.has_more);
        assert!(save_icon_set(&dir.0.join("icons"), "more", &IconPreferences::default()).is_err());
    }

    #[test]
    fn a_saved_set_carries_its_images_and_loading_keeps_them() {
        let dir = TestDir::new("save");
        let icons = dir.0.join("icons");
        let library = icons.join(ICON_LIBRARY_DIR);
        let added = add_to_library(&library, &dir.png("pdf.png", 8, 1)).unwrap();
        let id = save_icon_set(&icons, " Work ", &with_type(image(&added))).unwrap();
        assert!(save_icon_set(&icons, "work", &IconPreferences::default()).is_err());
        let inside = icons.join(&id).join(added.file_name().unwrap());
        assert!(inside.is_file());

        // The copy of the folder is all there is to share.
        fs::remove_file(&added).unwrap();
        let set = load_icon_set(&icons, &id).file.unwrap();
        assert_eq!(set.prefs, with_type(image(&inside)));

        let new_id = rename_icon_set(&icons, &id, "Home").unwrap();
        assert_eq!(load_icon_set(&icons, &new_id).name(), "Home");
        // Its images go back into the library under the same name.
        let moved = icons.join(&new_id).join(added.file_name().unwrap());
        assert_eq!(add_to_library(&library, &moved).unwrap(), added);
        delete_icon_set(&icons, &new_id).unwrap();
        assert!(added.is_file());
        assert!(list_icon_sets(&icons).sets.is_empty());
        assert!(delete_icon_set(&icons, ICON_LIBRARY_DIR).is_err());
    }

    #[test]
    fn a_set_cannot_leave_its_folder_and_a_broken_one_says_why() {
        let dir = TestDir::new("broken");
        let icons = dir.0.join("icons");
        dir.png("outside.png", 8, 0);
        dir.png("icons/s/big.png", 600, 0);
        fs::write(
            icons.join("s/set.toml"),
            "[types]\nfile-pdf = { image = \"../../outside.png\" }\nfile-text = { image = \"big.png\" }\n",
        )
        .unwrap();
        let set = load_icon_set(&icons, "s").file.unwrap();
        assert_eq!(set.prefs, IconPreferences::default());
        assert_eq!(set.warnings.len(), 2, "{:?}", set.warnings);

        for (content, why) in [("[types", "TOML"), ("base = 1", "inválido")] {
            fs::write(icons.join("s/set.toml"), content).unwrap();
            assert!(load_icon_set(&icons, "s").file.unwrap_err().contains(why));
        }
        let big = "#".repeat(MAX_ICON_SET_FILE_BYTES as usize + 1);
        fs::write(icons.join("s/set.toml"), big).unwrap();
        assert!(load_icon_set(&icons, "s")
            .file
            .unwrap_err()
            .contains("64 KiB"));
        assert!(load_icon_set(&icons, "../s").file.is_err());
    }
}
