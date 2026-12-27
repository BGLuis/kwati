//! Named colour themes: one TOML file per theme in the `themes` folder beside the settings file.
//! The folder is only ever read.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use toml::{Table, Value};

use crate::icons::{parse_icon_source_value, IconSource};

/// The id of the built-in theme, which no file provides.
pub const BUILT_IN_THEME: &str = "kwati";
pub const THEME_FILE_VERSION: i64 = 1;
pub const MAX_THEME_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_LISTED_THEMES: usize = 100;
/// A file full of unknown keys must not fill the settings screen.
const MAX_THEME_WARNINGS: usize = 20;

/// The colour tokens of `DESIGN.md` a theme file may set, in the order of [`ThemeColors`].
pub const THEME_TOKENS: [&str; 16] = [
    "bg",
    "surface",
    "surface-raised",
    "menu",
    "menu-hover",
    "segment",
    "border",
    "border-strong",
    "text",
    "text-muted",
    "accent",
    "on-accent",
    "selection",
    "secondary",
    "danger",
    "warning",
];

/// The `0xRRGGBB` colour of each of [`THEME_TOKENS`] that a mode table sets.
pub type ThemeColors = [Option<u32>; THEME_TOKENS.len()];

/// What a theme's `icons` names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeIcons {
    /// An icon theme or the built-in icons, for every type.
    Source(IconSource),
    /// An icon set of the user's `icons` folder.
    Set(String),
}

/// A theme file that could be read. It has `light`, `dark`, or a top-level `icons`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeFile {
    pub name: Option<String>,
    pub light: Option<ThemeColors>,
    pub dark: Option<ThemeColors>,
    /// The `icons` of the top level and of each mode table.
    pub icons: Option<ThemeIcons>,
    pub light_icons: Option<ThemeIcons>,
    pub dark_icons: Option<ThemeIcons>,
    /// What was ignored, in the language of the interface.
    pub warnings: Vec<String>,
}

impl ThemeFile {
    /// The icons of the mode in use. A theme with one mode table uses it in both modes.
    pub fn icons_for(&self, dark: bool) -> Option<&ThemeIcons> {
        let of_mode = match (self.light.is_some(), self.dark.is_some()) {
            (true, true) if dark => &self.dark_icons,
            (true, _) => &self.light_icons,
            (false, true) => &self.dark_icons,
            (false, false) => &None,
        };
        of_mode.as_ref().or(self.icons.as_ref())
    }
}

/// One theme of the folder, or why it cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeEntry {
    pub id: String,
    pub file: Result<ThemeFile, String>,
}

impl ThemeEntry {
    /// The name in the file, or the id when there is none.
    pub fn name(&self) -> &str {
        self.file
            .as_ref()
            .ok()
            .and_then(|file| file.name.as_deref())
            .unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThemeList {
    /// At most [`MAX_LISTED_THEMES`], in order of id.
    pub themes: Vec<ThemeEntry>,
    pub has_more: bool,
}

/// The `themes` folder beside `settings_path`.
pub fn themes_dir(settings_path: &Path) -> Option<PathBuf> {
    settings_path.parent().map(|dir| dir.join("themes"))
}

/// Whether `id` is one plain path component, so that it cannot leave the themes folder.
pub fn is_plain_theme_id(id: &str) -> bool {
    let mut components = Path::new(id).components();
    !id.contains(['/', '\\', '\0'])
        && matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(only)), None) if only == id
        )
}

/// Ids that already mean something in `settings.toml`, whatever their case.
pub fn is_reserved_theme_id(id: &str) -> bool {
    ["system", "light", "dark", BUILT_IN_THEME]
        .iter()
        .any(|reserved| id.eq_ignore_ascii_case(reserved))
}

/// Reads the theme `id` of `dir`.
pub fn load_theme(dir: &Path, id: &str) -> ThemeEntry {
    let file = if !is_plain_theme_id(id) {
        Err("Nome de tema inválido.".into())
    } else if is_reserved_theme_id(id) {
        Err("Nome reservado: renomeie o arquivo.".into())
    } else {
        read_theme_file(&dir.join(format!("{id}.toml"))).and_then(|text| parse_theme(&text))
    };
    ThemeEntry {
        id: id.to_owned(),
        file,
    }
}

/// Reads every `*.toml` of `dir`, up to the limit. A missing or unreadable folder is empty.
pub fn list_themes(dir: &Path) -> ThemeList {
    let Ok(read) = fs::read_dir(dir) else {
        return ThemeList::default();
    };
    let mut ids: Vec<String> = read
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            let id = name.to_str()?.strip_suffix(".toml")?;
            (!id.is_empty()).then(|| id.to_owned())
        })
        .collect();
    ids.sort_unstable();
    let has_more = ids.len() > MAX_LISTED_THEMES;
    ids.truncate(MAX_LISTED_THEMES);
    ThemeList {
        themes: ids.iter().map(|id| load_theme(dir, id)).collect(),
        has_more,
    }
}

fn read_theme_file(path: &Path) -> Result<String, String> {
    let describe = |err: io::Error| match err.kind() {
        io::ErrorKind::NotFound => "Arquivo não encontrado.".to_owned(),
        _ => format!("Não foi possível ler o arquivo: {err}"),
    };
    // Checked before opening: opening a named pipe would block.
    if !fs::metadata(path).map_err(describe)?.is_file() {
        return Err("Não é um arquivo comum.".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(describe)?
        .take(MAX_THEME_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(describe)?;
    if bytes.len() as u64 > MAX_THEME_FILE_BYTES {
        return Err("Arquivo maior que 64 KiB.".into());
    }
    String::from_utf8(bytes).map_err(|_| "O arquivo não é texto UTF-8.".into())
}

fn parse_theme(text: &str) -> Result<ThemeFile, String> {
    let table: Table = text
        .parse()
        .map_err(|err: toml::de::Error| format!("TOML inválido: {}", err.message()))?;
    let mut theme = ThemeFile {
        name: None,
        light: None,
        dark: None,
        icons: None,
        light_icons: None,
        dark_icons: None,
        warnings: Vec::new(),
    };
    let mut names_icons = false;
    for (key, value) in table {
        match (key.as_str(), value) {
            ("version", Value::Integer(version)) => {
                if version > THEME_FILE_VERSION {
                    theme.warnings.push(format!(
                        "Versão {version} mais nova que a suportada; só as chaves conhecidas valem."
                    ));
                }
            }
            ("version", _) => theme.warnings.push("`version` deve ser um número.".into()),
            ("name", Value::String(name)) => {
                theme.name = Some(name.trim().to_owned()).filter(|name| !name.is_empty());
            }
            ("name", _) => theme.warnings.push("`name` deve ser um texto.".into()),
            ("light", Value::Table(colors)) => {
                let (colors, icons) = parse_mode("light", colors, &mut theme.warnings);
                theme.light = Some(colors);
                theme.light_icons = icons;
            }
            ("dark", Value::Table(colors)) => {
                let (colors, icons) = parse_mode("dark", colors, &mut theme.warnings);
                theme.dark = Some(colors);
                theme.dark_icons = icons;
            }
            ("icons", value) => {
                names_icons = true;
                theme.icons = parse_icons("icons", &value, &mut theme.warnings);
            }
            _ => theme.warnings.push(format!("Chave desconhecida: `{key}`.")),
        }
    }
    if theme.light.is_none() && theme.dark.is_none() && !names_icons {
        return Err("Falta a tabela [light] ou [dark].".into());
    }
    theme.warnings.truncate(MAX_THEME_WARNINGS);
    Ok(theme)
}

/// An icon theme, `"built-in"`, or an icon set; a single image cannot be the icons of a theme.
fn parse_icons(key: &str, value: &Value, warnings: &mut Vec<String>) -> Option<ThemeIcons> {
    let set = value
        .get("set")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|set| is_plain_theme_id(set));
    let icons = match set {
        Some(set) => Some(ThemeIcons::Set(set.to_owned())),
        None => match parse_icon_source_value(value) {
            Ok(icons @ (IconSource::BuiltIn | IconSource::Theme(_))) => {
                Some(ThemeIcons::Source(icons))
            }
            Ok(IconSource::Image(_)) | Err(_) => None,
        },
    };
    if icons.is_none() {
        warnings.push(format!(
            "Ícones inválidos em `{key}`: use \"built-in\", {{ theme = \"...\" }} ou {{ set = \"...\" }}."
        ));
    }
    icons
}

fn parse_mode(
    mode: &str,
    table: Table,
    warnings: &mut Vec<String>,
) -> (ThemeColors, Option<ThemeIcons>) {
    let mut colors = ThemeColors::default();
    let mut icons = None;
    for (key, value) in table {
        if key == "icons" {
            icons = parse_icons(&format!("{mode}.icons"), &value, warnings);
            continue;
        }
        match THEME_TOKENS.iter().position(|token| *token == key) {
            Some(ix) => match value.as_str().and_then(parse_color) {
                Some(color) => colors[ix] = Some(color),
                None => warnings.push(format!("Cor inválida em `{mode}.{key}`: use #RRGGBB.")),
            },
            None => warnings.push(format!("Chave desconhecida: `{mode}.{key}`.")),
        }
    }
    (colors, icons)
}

fn parse_color(raw: &str) -> Option<u32> {
    let hex = raw.strip_prefix('#')?;
    // `from_str_radix` alone would accept a sign.
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("kwati_core_themes_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn load(&self, id: &str, content: &str) -> ThemeEntry {
            fs::write(self.0.join(format!("{id}.toml")), content).unwrap();
            load_theme(&self.0, id)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn token(name: &str) -> usize {
        THEME_TOKENS.iter().position(|t| *t == name).unwrap()
    }

    #[test]
    fn partial_palettes_of_one_and_two_modes() {
        let dir = TestDir::new("partial");
        let entry = dir.load(
            "blunt",
            "name = \"Blunt block\"\n[dark]\nbg = \"#0c0C0d\"\non-accent = \"#FF5A1F\"\n",
        );
        assert_eq!(entry.name(), "Blunt block");
        let file = entry.file.unwrap();
        assert!(file.warnings.is_empty());
        assert_eq!(file.light, None);
        let dark = file.dark.unwrap();
        assert_eq!(dark[token("bg")], Some(0x0C0C0D));
        assert_eq!(dark[token("on-accent")], Some(0xFF5A1F));
        assert_eq!(dark.iter().flatten().count(), 2);

        let both = dir.load("both", "name = \"\"\n[light]\n[dark]\n");
        assert_eq!(both.name(), "both");
        let file = both.file.unwrap();
        assert!(file.light.is_some() && file.dark.is_some());
    }

    #[test]
    fn invalid_colours_and_unknown_keys_warn_and_are_left_out() {
        let dir = TestDir::new("warnings");
        let file = dir
            .load(
                "w",
                "version = 2\nradius = 3\n[dark]\nbg = \"#FFF\"\ntext = \"#11223344\"\n\
                 accent = \"#+12345\"\nsurface = 3\nscrim = \"#000000\"\n",
            )
            .file
            .unwrap();
        assert_eq!(file.dark.unwrap().iter().flatten().count(), 0);
        assert_eq!(file.warnings.len(), 7, "{:?}", file.warnings);
        assert!(file.warnings.iter().any(|w| w.contains("dark.scrim")));
    }

    fn icon_theme(name: &str) -> ThemeIcons {
        ThemeIcons::Source(IconSource::Theme(name.into()))
    }

    #[test]
    fn the_icons_of_a_mode_win_over_the_top_level_ones() {
        let dir = TestDir::new("icons");
        let file = dir
            .load(
                "both",
                "icons = { theme = \"Top\" }\n[light]\n[dark]\nicons = \"theme:Night\"\n",
            )
            .file
            .unwrap();
        assert!(file.warnings.is_empty(), "{:?}", file.warnings);
        assert_eq!(file.icons_for(false), Some(&icon_theme("Top")));
        assert_eq!(file.icons_for(true), Some(&icon_theme("Night")));

        let one = dir
            .load("one", "[dark]\nicons = \"built-in\"\n")
            .file
            .unwrap();
        assert_eq!(
            one.icons_for(false),
            Some(&ThemeIcons::Source(IconSource::BuiltIn))
        );
        assert_eq!(
            one.icons_for(true),
            Some(&ThemeIcons::Source(IconSource::BuiltIn))
        );

        let none = dir.load("none", "[dark]\n").file.unwrap();
        assert_eq!(none.icons_for(true), None);
    }

    #[test]
    fn a_theme_names_an_icon_set() {
        let dir = TestDir::new("set");
        let file = dir
            .load(
                "s",
                "icons = { set = \"Mine\" }\n[dark]\nicons = { set = \"../x\" }\n",
            )
            .file
            .unwrap();
        assert_eq!(file.icons_for(true), Some(&ThemeIcons::Set("Mine".into())));
        assert_eq!(file.warnings.len(), 1, "{:?}", file.warnings);
    }

    #[test]
    fn a_file_with_only_icons_is_valid() {
        let dir = TestDir::new("icons_only");
        let file = dir
            .load("only", "icons = \"theme:Papirus\"\n")
            .file
            .unwrap();
        assert!(file.light.is_none() && file.dark.is_none());
        assert_eq!(file.icons_for(true), Some(&icon_theme("Papirus")));
    }

    #[test]
    fn invalid_icons_warn_and_the_next_level_applies() {
        let dir = TestDir::new("bad_icons");
        let file = dir
            .load(
                "bad",
                "icons = \"theme:Top\"\n[light]\nicons = { image = \"/a.png\" }\n[dark]\nicons = 1\n",
            )
            .file
            .unwrap();
        assert_eq!(file.warnings.len(), 2, "{:?}", file.warnings);
        assert_eq!(file.icons_for(false), Some(&icon_theme("Top")));
        assert_eq!(file.icons_for(true), Some(&icon_theme("Top")));

        let file = dir.load("only", "icons = \"papirus\"\n").file.unwrap();
        assert_eq!(file.warnings.len(), 1);
        assert_eq!(file.icons_for(false), None);
    }

    #[test]
    fn unusable_files_give_a_reason() {
        let dir = TestDir::new("broken");
        for (id, content) in [
            ("syntax", "[dark"),
            ("empty", "name = \"x\"\n"),
            ("not-a-table", "dark = 1\n"),
        ] {
            assert!(dir.load(id, content).file.is_err(), "{id}");
        }
        let big = format!("[dark]\n#{}\n", "x".repeat(MAX_THEME_FILE_BYTES as usize));
        assert!(dir.load("big", &big).file.unwrap_err().contains("64 KiB"));
        fs::create_dir(dir.0.join("folder.toml")).unwrap();
        assert!(load_theme(&dir.0, "folder").file.is_err());
        assert!(load_theme(&dir.0, "absent").file.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_theme_is_followed() {
        let dir = TestDir::new("symlink");
        fs::write(dir.0.join("target"), "[dark]\n").unwrap();
        std::os::unix::fs::symlink(dir.0.join("target"), dir.0.join("link.toml")).unwrap();
        assert!(load_theme(&dir.0, "link").file.is_ok());
    }

    #[test]
    fn reserved_and_escaping_ids_are_refused() {
        let dir = TestDir::new("ids");
        for id in ["Dark", "system", "light", "KWATI"] {
            assert!(dir.load(id, "[dark]\n").file.is_err(), "{id}");
        }
        fs::create_dir(dir.0.join("sub")).unwrap();
        fs::write(dir.0.join("sub/a.toml"), "[dark]\n").unwrap();
        for id in ["sub/a", "..", ".", "", "../a", "a\\b", "/etc/a"] {
            assert!(!is_plain_theme_id(id), "{id}");
            assert!(load_theme(&dir.0, id).file.is_err(), "{id}");
        }
        assert!(is_plain_theme_id("blunt-block"));
    }

    #[test]
    fn the_list_is_ordered_by_id_and_capped() {
        let dir = TestDir::new("list");
        assert_eq!(list_themes(&dir.0.join("absent")), ThemeList::default());
        for i in 0..=MAX_LISTED_THEMES {
            fs::write(dir.0.join(format!("t{i:03}.toml")), "[dark]\n").unwrap();
        }
        fs::write(dir.0.join("notes.txt"), "").unwrap();
        let list = list_themes(&dir.0);
        assert!(list.has_more);
        assert_eq!(list.themes.len(), MAX_LISTED_THEMES);
        assert_eq!(list.themes[0].id, "t000");
        assert_eq!(list.themes.last().unwrap().id, "t099");
    }
}
