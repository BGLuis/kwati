use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::channel::oneshot;
use gpui::{
    div, px, rgb, size, App, AppContext as _, Asset, AssetSource, Context, Hsla, IntoElement,
    Render, TestAppContext, VisualTestContext, Window,
};
use kwati_core::{
    list_installed_themes, IconColor, IconConfig, IconGroup, IconPreferences, IconResolver,
    IconSource, Location, MotionPreference, PlaceEntry, ResolvedIcon,
};
use kwati_gui::components::{resolve_icon_color, Assets, IconName};
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::views::settings_view::SettingsSectionId;
use kwati_gui::views::{MainView, SettingsView};
use kwati_gui::windows::WindowRegistry;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "kwati_gui_icon_theme_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_index_theme(theme_dir: &Path, name: &str, inherits: Option<&str>) {
    fs::create_dir_all(theme_dir.join("16x16/places")).unwrap();
    fs::create_dir_all(theme_dir.join("16x16/mimetypes")).unwrap();
    let mut ini = format!("[Icon Theme]\nName={name}\n");
    if let Some(parent) = inherits {
        ini.push_str(&format!("Inherits={parent}\n"));
    }
    ini.push_str(
        "Directories=16x16/places,16x16/mimetypes\n\n\
         [16x16/places]\nSize=16\nContext=Places\nType=Fixed\n\n\
         [16x16/mimetypes]\nSize=16\nContext=MimeTypes\nType=Fixed\n",
    );
    fs::write(theme_dir.join("index.theme"), ini).unwrap();
}

const SAMPLE_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M2 2h12v12H2z"/></svg>"#;

const MINIMAL_PNG: [u8; 67] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];

#[test]
fn icon_theme_inherits_from_parent_and_falls_back_to_spec_and_builtin() {
    let dir = TempDir::new("inherits");
    let themes_root = dir.path.join("icons");
    let parent_dir = themes_root.join("parent-theme");
    let child_dir = themes_root.join("child-theme");

    write_index_theme(&parent_dir, "ParentTheme", None);
    write_index_theme(&child_dir, "ChildTheme", Some("ParentTheme"));

    // Child only provides generic `folder.svg` (no `folder-download`).
    let child_folder = child_dir.join("16x16/places/folder.svg");
    fs::write(&child_folder, SAMPLE_SVG).unwrap();

    // Parent provides `application-pdf.svg`, missing in child.
    let parent_pdf = parent_dir.join("16x16/mimetypes/application-pdf.svg");
    fs::write(&parent_pdf, SAMPLE_SVG).unwrap();

    // Neither theme provides `file-ebook` (`application-epub+zip` / `x-office-document` / `text-x-generic`).
    let resolver = IconResolver::with_base_paths(vec![themes_root]);
    let prefs = IconPreferences {
        base: IconSource::Theme("ChildTheme".into()),
        ..IconPreferences::default()
    };

    // FolderDownloads resolves to `folder` in child theme when `folder-download` is absent.
    assert_eq!(
        resolver.resolve(&prefs, IconName::FolderDownloads.key_name(), 16),
        ResolvedIcon::Image {
            path: child_folder,
            is_symbolic: false,
        }
    );

    // Icon missing in child resolves from parent via `Inherits`.
    assert_eq!(
        resolver.resolve(&prefs, IconName::FilePdf.key_name(), 16),
        ResolvedIcon::Image {
            path: parent_pdf,
            is_symbolic: false,
        }
    );

    // Icon missing in both resolves to BuiltIn.
    assert_eq!(
        resolver.resolve(&prefs, IconName::FileEbook.key_name(), 16),
        ResolvedIcon::BuiltIn
    );
}

/// A small copy of the layout of Breeze: `<context>/<size>` folders and names that are not those
/// of the folders. Breeze Dark has no PDF icon, so that it must come from its parent.
fn write_breeze(themes_root: &Path) {
    for (folder, name, inherits, icons) in [
        (
            "breeze",
            "Breeze",
            "hicolor",
            &[
                "places/16/folder",
                "mimetypes/16/text-x-generic",
                "mimetypes/16/application-pdf",
            ][..],
        ),
        (
            "breeze-dark",
            "Breeze Dark",
            "breeze,hicolor",
            &[
                "places/16/folder",
                "places/48/folder",
                "mimetypes/16/text-x-generic",
            ][..],
        ),
    ] {
        let theme = themes_root.join(folder);
        for icon in icons {
            let path = theme.join(format!("{icon}.svg"));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, SAMPLE_SVG).unwrap();
        }
        let index = format!(
            "[Icon Theme]\nName={name}\nName[pt_BR]=Brisa\nInherits={inherits}\n\
             KDE-Extensions=.svg\n\n########## Directories\n\
             Directories=mimetypes/16,places/16,places/48\n\
             ScaledDirectories=mimetypes/16@2x,places/16@2x\n\n\
             #16x16 - Fixed size - For small file type icons\n\
             [mimetypes/16]\nSize=16\nContext=MimeTypes\nType=Fixed\n\n\
             [mimetypes/16@2x]\nSize=16\nScale=2\nContext=MimeTypes\nType=Fixed\n\n\
             [places/16]\nSize=16\nContext=Places\nType=Fixed\nMinSize=16\n\n\
             [places/16@2x]\nSize=16\nScale=2\nContext=Places\nType=Fixed\nMinSize=16\n\n\
             [places/48]\nSize=48\nContext=Places\nType=Fixed\n"
        );
        fs::write(theme.join("index.theme"), index).unwrap();
    }
}

fn assert_breeze_dark_resolves(resolver: &IconResolver, themes_root: &Path) {
    assert_resolves_as_breeze_dark("Breeze Dark", resolver, themes_root);
}

fn assert_resolves_as_breeze_dark(theme: &str, resolver: &IconResolver, themes_root: &Path) {
    let prefs = IconPreferences {
        base: IconSource::Theme(theme.into()),
        ..IconPreferences::default()
    };
    for (icon, size, file) in [
        (IconName::Folder, 16, "breeze-dark/places/16/folder.svg"),
        (IconName::Folder, 48, "breeze-dark/places/48/folder.svg"),
        (
            IconName::FileText,
            16,
            "breeze-dark/mimetypes/16/text-x-generic.svg",
        ),
        (
            IconName::FilePdf,
            16,
            "breeze/mimetypes/16/application-pdf.svg",
        ),
    ] {
        assert_eq!(
            resolver.resolve(&prefs, icon.key_name(), size),
            ResolvedIcon::Image {
                path: themes_root.join(file),
                is_symbolic: false,
            }
        );
    }
}

#[test]
fn breeze_dark_gives_its_own_icons_and_those_of_breeze() {
    let dir = TempDir::new("breeze");
    write_breeze(&dir.path);
    assert_breeze_dark_resolves(
        &IconResolver::with_base_paths(vec![dir.path.clone()]),
        &dir.path,
    );
}

#[test]
fn a_folder_without_an_index_adds_icons_to_the_theme_of_its_name() {
    let dir = TempDir::new("added_icons");
    let (own, system) = (dir.path.join("own"), dir.path.join("system"));
    write_breeze(&system);
    let added = own.join("breeze-dark/mimetypes/16/application-pdf.svg");
    fs::create_dir_all(added.parent().unwrap()).unwrap();
    fs::write(&added, SAMPLE_SVG).unwrap();

    let prefs = IconPreferences {
        base: IconSource::Theme("breeze-dark".into()),
        ..IconPreferences::default()
    };
    assert_eq!(
        IconResolver::with_base_paths(vec![own, system]).resolve(&prefs, "file-pdf", 16),
        ResolvedIcon::Image {
            path: added,
            is_symbolic: false,
        }
    );
}

/// The index of a cursor theme of KDE: a name, and nothing that leads to an icon.
fn write_cursor_theme(theme_dir: &Path, name: &str) {
    fs::create_dir_all(theme_dir.join("cursors")).unwrap();
    let index = format!("[Icon Theme]\nName={name}\nComment={name} by the KDE VDG\n");
    fs::write(theme_dir.join("index.theme"), index).unwrap();
}

#[test]
fn an_exact_size_in_any_folder_beats_a_close_one_in_the_first() {
    let dir = TempDir::new("exact_size");
    let (own, system) = (dir.path.join("own"), dir.path.join("system"));
    write_breeze(&system);
    let own_large = own.join("breeze-dark/places/48/folder.svg");
    fs::create_dir_all(own_large.parent().unwrap()).unwrap();
    fs::write(&own_large, SAMPLE_SVG).unwrap();

    let resolver = IconResolver::with_base_paths(vec![own, system.clone()]);
    let prefs = IconPreferences {
        base: IconSource::Theme("breeze-dark".into()),
        ..IconPreferences::default()
    };
    for (size, path) in [
        (16, system.join("breeze-dark/places/16/folder.svg")),
        (48, own_large),
    ] {
        assert_eq!(
            resolver.resolve(&prefs, "folder", size),
            ResolvedIcon::Image {
                path,
                is_symbolic: false,
            }
        );
    }
}

#[test]
fn a_cursor_theme_in_a_folder_of_the_same_name_does_not_hide_the_icons() {
    let dir = TempDir::new("same_folder");
    let (own, system) = (dir.path.join("own"), dir.path.join("system"));
    write_cursor_theme(&own.join("breeze-dark"), "Breeze Dark");
    write_breeze(&system);
    assert_resolves_as_breeze_dark(
        "breeze-dark",
        &IconResolver::with_base_paths(vec![own, system.clone()]),
        &system,
    );
}

/// The test `name` again, in a process of its own: the folders of the system come from variables
/// that all tests of a process share.
#[cfg(target_os = "linux")]
fn run_alone(name: &str, themes_root: &Path, variables: &[(&str, &Path)]) {
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture"])
        .env("KWATI_TEST_THEMES_ROOT", themes_root)
        .envs(variables.iter().copied())
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_theme_installed_while_kwati_runs_is_listed_and_drawn() {
    let Some(themes_root) = std::env::var_os("KWATI_TEST_THEMES_ROOT").map(PathBuf::from) else {
        let dir = TempDir::new("installed_late");
        let themes_root = dir.path.join("data/icons");
        fs::create_dir_all(&themes_root).unwrap();
        return run_alone(
            "a_theme_installed_while_kwati_runs_is_listed_and_drawn",
            &themes_root,
            &[
                ("HOME", &dir.path),
                ("XDG_DATA_HOME", &dir.path.join("data")),
                ("XDG_DATA_DIRS", &dir.path.join("none")),
            ],
        );
    };

    assert!(list_installed_themes().is_empty());
    write_breeze(&themes_root);
    assert_eq!(list_installed_themes(), ["Breeze", "Breeze Dark"]);
    assert_breeze_dark_resolves(&IconResolver::new(), &themes_root);
}

#[cfg(target_os = "linux")]
#[test]
fn a_cursor_theme_is_not_taken_for_the_icon_theme_of_its_name() {
    let Some(themes_root) = std::env::var_os("KWATI_TEST_THEMES_ROOT").map(PathBuf::from) else {
        let dir = TempDir::new("cursors");
        let own = dir.path.join("data/icons");
        write_cursor_theme(&own.join("breeze_cursors"), "Breeze Dark");
        write_cursor_theme(&own.join("Breeze_Light"), "Breeze Light");
        fs::create_dir_all(own.join("mine")).unwrap();
        fs::write(
            own.join("mine/index.theme"),
            "[Icon Theme]\nName=My theme\nInherits=breeze-dark\n",
        )
        .unwrap();
        let themes_root = dir.path.join("system/icons");
        write_breeze(&themes_root);
        return run_alone(
            "a_cursor_theme_is_not_taken_for_the_icon_theme_of_its_name",
            &themes_root,
            &[
                ("HOME", &dir.path),
                ("XDG_DATA_HOME", &dir.path.join("data")),
                ("XDG_DATA_DIRS", &dir.path.join("system")),
            ],
        );
    };

    let resolver = IconResolver::new();
    assert_resolves_as_breeze_dark("My theme", &resolver, &themes_root);
    assert_breeze_dark_resolves(&resolver, &themes_root);
    assert_eq!(
        list_installed_themes(),
        ["Breeze", "Breeze Dark", "My theme"]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_listed_theme_is_drawn_when_the_data_variables_are_empty() {
    let Some(themes_root) = std::env::var_os("KWATI_TEST_THEMES_ROOT").map(PathBuf::from) else {
        let dir = TempDir::new("empty_variables");
        let themes_root = dir.path.join(".local/share/icons");
        write_breeze(&themes_root);
        return run_alone(
            "a_listed_theme_is_drawn_when_the_data_variables_are_empty",
            &themes_root,
            &[
                ("HOME", &dir.path),
                ("XDG_DATA_HOME", Path::new("")),
                ("XDG_DATA_DIRS", Path::new("")),
            ],
        );
    };

    assert!(list_installed_themes().contains(&"Breeze Dark".to_string()));
    assert_breeze_dark_resolves(&IconResolver::new(), &themes_root);
}

#[test]
fn icon_theme_deleted_custom_image_falls_back_to_builtin_and_symbolic_svg_loads() {
    let dir = TempDir::new("deleted_image");
    let custom_png = dir.path.join("custom-pdf.png");
    fs::write(&custom_png, MINIMAL_PNG).unwrap();

    let symbolic_svg = dir.path.join("custom-symbolic.svg");
    fs::write(&symbolic_svg, SAMPLE_SVG).unwrap();

    let resolver = IconResolver::with_base_paths(vec![dir.path.join("no-themes")]);
    let mut prefs = IconPreferences::default();
    prefs.set_type_override("file-pdf", Some(IconSource::Image(custom_png.clone())));
    prefs.set_type_override(
        "file-markdown",
        Some(IconSource::Image(symbolic_svg.clone())),
    );

    assert_eq!(
        resolver.resolve(&prefs, IconName::FilePdf.key_name(), 16),
        ResolvedIcon::Image {
            path: custom_png.clone(),
            is_symbolic: false,
        }
    );

    assert_eq!(
        resolver.resolve(&prefs, IconName::FileMarkdown.key_name(), 16),
        ResolvedIcon::Image {
            path: symbolic_svg.clone(),
            is_symbolic: true,
        }
    );

    // Assets serves `fs-symbolic:` SVGs and rejects non-SVG files.
    let loaded = Assets
        .load(&format!("fs-symbolic:{}", symbolic_svg.display()))
        .unwrap();
    assert!(loaded.is_some());
    assert!(Assets
        .load(&format!("fs-symbolic:{}", custom_png.display()))
        .unwrap()
        .is_none());

    // Deleting the custom PNG makes it resolve cleanly back to BuiltIn.
    fs::remove_file(&custom_png).unwrap();
    assert_eq!(
        resolver.resolve(&prefs, IconName::FilePdf.key_name(), 16),
        ResolvedIcon::BuiltIn
    );
}

#[gpui::test]
fn the_settings_warn_about_a_chosen_theme_that_gives_no_icon(cx: &mut TestAppContext) {
    let dir = TempDir::new("no_icons");
    write_breeze(&dir.path);
    write_index_theme(&dir.path.join("cursors"), "Cursors", Some("hicolor"));
    // What every theme falls back to does not make up for a theme without icons.
    write_index_theme(&dir.path.join("hicolor"), "Hicolor", None);
    fs::write(dir.path.join("hicolor/16x16/places/folder.svg"), SAMPLE_SVG).unwrap();

    let resolver = Arc::new(IconResolver::with_base_paths(vec![dir.path.clone()]));
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.path.clone())).with_icon_resolver(Arc::clone(&resolver))
    });
    cx.update(|cx| cx.set_global(Theme::light()));
    let (view, cx) = cx.add_window_view(|_, cx| SettingsView::new(state, cx));
    view.update(cx, |view, cx| {
        view.select_section(SettingsSectionId::Icons, cx);
    });
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.installed_themes(), list_installed_themes());
    });

    let theme = |name: &str| IconSource::Theme(name.into());
    for (base, documents, warns) in [
        (IconSource::BuiltIn, None, false),
        (theme("Cursors"), None, true),
        (theme("Breeze Dark"), None, false),
        (theme("Not installed"), None, true),
        (theme("Hicolor"), None, false),
        (theme("Breeze"), Some(theme("Cursors")), true),
    ] {
        view.update(cx, |view, cx| {
            view.set_icon_base(base.clone(), cx).unwrap();
            view.set_icon_group_override(IconGroup::Documents, documents, cx)
                .unwrap();
        });
        cx.run_until_parked();
        let warning = cx.debug_bounds("settings-icon-theme-warning");
        assert_eq!(warning.is_some(), warns, "{base:?}");
    }
}

#[gpui::test]
fn a_chosen_theme_installed_later_is_drawn_once_the_settings_open(cx: &mut TestAppContext) {
    assert_opening_settings_draws_a_theme_installed_later(false, cx);
}

#[gpui::test]
fn a_chosen_theme_installed_later_is_drawn_when_the_settings_close_at_once(
    cx: &mut TestAppContext,
) {
    assert_opening_settings_draws_a_theme_installed_later(true, cx);
}

fn assert_opening_settings_draws_a_theme_installed_later(
    close_at_once: bool,
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("chosen_first");
    let (folder, themes_root) = (dir.path.join("workspace"), dir.path.join("icons"));
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::create_dir_all(&themes_root).unwrap();

    let resolver = Arc::new(IconResolver::with_base_paths(vec![themes_root.clone()]));
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            let mut state =
                AppState::new(Location::Local(folder.clone())).with_icon_resolver(resolver);
            state.settings.motion_preference = MotionPreference::Reduced;
            state.settings.places = Some(vec![PlaceEntry::folder("Place", folder.clone())]);
            state
                .set_icon_base(IconSource::Theme("Breeze Dark".into()))
                .unwrap();
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    let pictures = |cx: &mut VisualTestContext| cx.painted().matches("PolychromeSprite").count();
    assert_eq!(pictures(cx), 0);

    write_breeze(&themes_root);
    let app_state = main.read_with(cx, |main, _| main.app_state.clone());
    let settings = cx.update(|_, cx| {
        WindowRegistry::open_settings(app_state, cx).unwrap();
        WindowRegistry::settings(cx).unwrap()
    });
    if !close_at_once {
        cx.run_until_parked();
    }
    settings
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    let with_sidebar = pictures(cx);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_sidebar_open(false);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let without_sidebar = pictures(cx);
    assert!(without_sidebar > 0, "the list does not use the theme");
    assert!(
        with_sidebar > without_sidebar,
        "the sidebar does not use the theme"
    );
}

#[gpui::test]
fn icon_theme_renders_custom_and_deleted_images_without_panic(cx: &mut TestAppContext) {
    let dir = TempDir::new("gui_render");
    let folder_dir = dir.path.join("workspace");
    fs::create_dir_all(folder_dir.join("sub")).unwrap();
    let pdf_file = folder_dir.join("invoice.pdf");
    fs::write(&pdf_file, b"%PDF-1.4\n").unwrap();

    let custom_png = dir.path.join("custom.png");
    fs::write(&custom_png, MINIMAL_PNG).unwrap();
    let missing_png = dir.path.join("missing.png");

    let themes_root = dir.path.join("themes");
    write_index_theme(&themes_root.join("fixture"), "Fixture", None);
    fs::write(
        themes_root.join("fixture/16x16/places/folder.svg"),
        SAMPLE_SVG,
    )
    .unwrap();

    let resolver = Arc::new(IconResolver::with_base_paths(vec![themes_root]));
    let (_main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            let mut s =
                AppState::new(Location::Local(folder_dir.clone())).with_icon_resolver(resolver);
            s.set_icon_base(IconSource::Theme("Fixture".into()))
                .unwrap();
            s.set_icon_type_override("file-pdf", Some(IconSource::Image(custom_png.clone())))
                .unwrap();
            s.set_icon_type_override("file-text", Some(IconSource::Image(missing_png)))
                .unwrap();
            s.reload_entries();
            s.select_location(Location::Local(pdf_file.clone()));
            s
        });
        MainView::new(state, window, cx)
    });

    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
}

#[gpui::test]
fn an_icon_that_finishes_loading_shows_in_every_pane_that_uses_it(cx: &mut TestAppContext) {
    let dir = TempDir::new("two_panes");
    let folder = dir.path.join("workspace");
    fs::create_dir_all(folder.join("sub")).unwrap();
    let custom_png = dir.path.join("custom.png");
    fs::write(&custom_png, MINIMAL_PNG).unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(folder.clone()));
            state.settings.motion_preference = MotionPreference::Reduced;
            state.settings.places = Some(vec![PlaceEntry::folder("Place", folder.clone())]);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    let pictures = |cx: &mut VisualTestContext| cx.painted().matches("PolychromeSprite").count();
    assert_eq!(pictures(cx), 0);

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    state.update(cx, |state, cx| {
        state.set_icon_base(IconSource::Image(custom_png)).unwrap();
        cx.notify();
    });
    cx.run_until_parked();
    let shown = pictures(cx);
    cx.update(|window, _| window.refresh());
    let drawn_anew = pictures(cx);
    assert!(drawn_anew >= 2, "the sidebar and the list use the icon");
    assert_eq!(shown, drawn_anew, "a pane is still without the icon");
}

thread_local! {
    static LOADS: RefCell<VecDeque<oneshot::Receiver<&'static str>>> = RefCell::default();
}

/// Each load ends when the test answers it.
enum AnsweredAsset {}

impl Asset for AnsweredAsset {
    type Source = ();
    type Output = &'static str;

    fn load(_: (), _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let answer = LOADS.with_borrow_mut(|loads| loads.pop_front().unwrap());
        async move { answer.await.unwrap() }
    }
}

struct AssetView {
    shown: Option<&'static str>,
}

impl Render for AssetView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.shown = window.use_asset::<AnsweredAsset>(&(), cx);
        div()
    }
}

#[gpui::test]
fn an_asset_removed_while_it_loads_shows_once_loaded_again(cx: &mut TestAppContext) {
    for first_load_ends_first in [true, false] {
        let (first, first_load) = oneshot::channel();
        let (second, second_load) = oneshot::channel();
        LOADS.set([first_load, second_load].into());
        cx.update(|cx| cx.remove_asset::<AnsweredAsset>(&()));
        let (view, cx) = cx.add_window_view(|_, _| AssetView { shown: None });
        cx.update(|_, cx| cx.remove_asset::<AnsweredAsset>(&()));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(LOADS.with_borrow(|loads| loads.is_empty()));

        if first_load_ends_first {
            first.send("old").unwrap();
            cx.run_until_parked();
            second.send("new").unwrap();
        } else {
            second.send("new").unwrap();
            cx.run_until_parked();
            let shown = view.read_with(cx, |view, _| view.shown);
            assert_eq!(shown, Some("new"));
            first.send("old").unwrap();
        }
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.shown), Some("new"));
    }
}

#[test]
fn resolve_icon_color_gives_pdf_the_documents_colour_by_default_and_honors_user_overrides() {
    let dir = TempDir::new("color_overrides");
    let icons_path = dir.path.join("icons.toml");

    let light = Theme::light();
    let dark = Theme::dark();
    let defaults = IconPreferences::default();

    // PDF defaults to the blue of the documents family in both themes, distinct from generic file/text color.
    let pdf_light = resolve_icon_color(IconName::FilePdf.key_name(), &defaults, &light);
    let pdf_dark = resolve_icon_color(IconName::FilePdf.key_name(), &defaults, &dark);
    let text_light: Hsla = light.text.into();
    let text_dark: Hsla = dark.text.into();
    assert_ne!(pdf_light, text_light);
    assert_ne!(pdf_dark, text_dark);
    assert_eq!(pdf_light, rgb(0x1E5AA8).into());
    assert_eq!(pdf_dark, rgb(0x7AAEF2).into());

    // Folders default to theme accent.
    assert_eq!(
        resolve_icon_color(IconName::Folder.key_name(), &defaults, &dark),
        dark.accent.into()
    );

    // AppState setters persist color overrides to icons.toml and follow precedence.
    let mut state =
        AppState::new(Location::Local(dir.path.clone())).with_icons_path(Some(icons_path.clone()));
    state.set_icon_base_color(Some(IconColor::Muted)).unwrap();
    assert_eq!(
        resolve_icon_color(
            IconName::FileCode.key_name(),
            &state.icon_config.active,
            &dark
        ),
        dark.text_muted.into()
    );

    state
        .set_icon_group_color_override(IconGroup::Documents, Some(IconColor::rgb(0x2563EB)))
        .unwrap();
    assert_eq!(
        resolve_icon_color(
            IconName::FilePdf.key_name(),
            &state.icon_config.active,
            &dark
        ),
        rgb(0x2563EB).into()
    );

    state
        .set_icon_type_color_override("file-pdf", Some(IconColor::rgb(0xDC2626)))
        .unwrap();
    assert_eq!(
        resolve_icon_color(
            IconName::FilePdf.key_name(),
            &state.icon_config.active,
            &dark
        ),
        rgb(0xDC2626).into()
    );

    let reloaded = IconConfig::load_from(&icons_path).unwrap();
    assert_eq!(
        resolve_icon_color(IconName::FilePdf.key_name(), &reloaded.active, &dark),
        rgb(0xDC2626).into()
    );
}
