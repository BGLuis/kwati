use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::channel::oneshot;
use gpui::{
    div, px, rgb, size, App, AppContext as _, Asset, AssetSource, Context, Entity, Hsla,
    IntoElement, Modifiers, Render, TestAppContext, VisualTestContext, Window,
};
use kwati_core::{
    IconColor, IconConfig, IconGroup, IconPreferences, IconResolver, IconSource, Location,
    MotionPreference, PlaceEntry, ResolvedIcon, ThemePreference,
};
use kwati_gui::components::{resolve_icon_color, Assets, IconName};
use kwati_gui::motion::set_active_motion_preference;
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::views::settings_view::SettingsSectionId;
use kwati_gui::views::MainView;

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
        base: Some(IconSource::Theme("ChildTheme".into())),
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

/// An app over a temporary folder with the icon themes `Day`, `Night`, and `Other`, started with
/// the colour theme `content`.
struct Themed {
    dir: TempDir,
    resolver: Arc<IconResolver>,
}

impl Themed {
    fn new(name: &str, content: &str) -> Self {
        let dir = TempDir::new(name);
        fs::create_dir_all(dir.path.join("themes")).unwrap();
        fs::create_dir_all(dir.path.join("workspace/sub")).unwrap();
        fs::write(dir.path.join("settings.toml"), "theme = \"mine\"\n").unwrap();
        fs::write(dir.path.join("themes/mine.toml"), content).unwrap();
        for theme in ["Day", "Night", "Other"] {
            Self::install(&dir.path, theme);
        }
        let resolver = Arc::new(IconResolver::with_base_paths(vec![dir.path.join("icons")]));
        Self { dir, resolver }
    }

    fn install(root: &Path, theme: &str) {
        let theme_dir = root.join("icons").join(theme);
        write_index_theme(&theme_dir, theme, None);
        fs::write(theme_dir.join("16x16/places/folder.png"), MINIMAL_PNG).unwrap();
    }

    fn open<'a>(
        &self,
        cx: &'a mut TestAppContext,
    ) -> (
        Entity<MainView>,
        Entity<AppState>,
        &'a mut VisualTestContext,
    ) {
        let (main, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| {
                let mut state = AppState::new(Location::Local(self.dir.path.join("workspace")))
                    .with_icon_resolver(self.resolver.clone())
                    .with_icons_path(Some(self.dir.path.join("icons.toml")));
                state
                    .load_settings_from(&self.dir.path.join("settings.toml"))
                    .unwrap();
                // After the load, which brings its own: a moving icon has sizes of its own.
                state.settings.motion_preference = MotionPreference::Reduced;
                set_active_motion_preference(MotionPreference::Reduced);
                state.attach(cx);
                state.reload_entries();
                state
            });
            MainView::new(state, window, cx)
        });
        cx.simulate_resize(size(px(1024.), px(720.)));
        cx.run_until_parked();
        let state = main.read_with(cx, |main, _| main.app_state.clone());
        (main, state, cx)
    }
}

/// The base of the icons on screen.
fn drawn_base(state: &Entity<AppState>, cx: &mut VisualTestContext) -> Option<IconSource> {
    state.read_with(cx, |state, _| {
        let prefs = state.icon_preferences();
        std::iter::successors(Some(&*prefs), |layer| layer.fallback.as_deref())
            .find_map(|layer| layer.base.clone())
    })
}

fn icons_of(theme: &str) -> Option<IconSource> {
    Some(IconSource::Theme(theme.into()))
}

fn set_mode(state: &Entity<AppState>, mode: ThemePreference, cx: &mut VisualTestContext) {
    state.update(cx, |state, cx| {
        state
            .update_settings(|settings| {
                settings.theme.mode = mode;
                Ok(())
            })
            .unwrap();
        cx.notify();
    });
}

const DAY_AND_NIGHT: &str = "[light]\nicons = \"theme:Day\"\n[dark]\nicons = \"theme:Night\"\n";

#[gpui::test]
fn the_icons_of_the_theme_follow_the_mode_without_drawing_from_disk(cx: &mut TestAppContext) {
    let app = Themed::new("follow_mode", DAY_AND_NIGHT);
    let (_, state, cx) = app.open(cx);
    assert_eq!(drawn_base(&state, cx), icons_of("Day"));
    assert!(cx.painted().contains("PolychromeSprite"));
    let read_while_drawing = app.resolver.uncached_resolves();

    set_mode(&state, ThemePreference::Dark, cx);
    // The lookup has not run yet: the icons on screen are the previous ones.
    assert_eq!(drawn_base(&state, cx), icons_of("Day"));
    cx.run_until_parked();
    assert_eq!(drawn_base(&state, cx), icons_of("Night"));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(app.resolver.uncached_resolves(), read_while_drawing);
    assert!(cx.painted().contains("PolychromeSprite"));

    // Two changes before either lookup ran: the last one counts.
    set_mode(&state, ThemePreference::Light, cx);
    set_mode(&state, ThemePreference::Dark, cx);
    cx.run_until_parked();
    assert_eq!(drawn_base(&state, cx), icons_of("Night"));
    assert!(!app.dir.path.join("icons.toml").exists());
}

#[gpui::test]
fn the_choices_of_icons_toml_win_over_the_theme(cx: &mut TestAppContext) {
    let app = Themed::new("precedence", DAY_AND_NIGHT);
    let (_, state, cx) = app.open(cx);
    let source = |state: &Entity<AppState>, key: &'static str, cx: &mut VisualTestContext| {
        state.read_with(cx, move |state, _| {
            state.icon_preferences().effective_source(key).clone()
        })
    };
    state.update(cx, |state, cx| {
        state
            .set_icon_group_override(IconGroup::Documents, icons_of("Other"))
            .unwrap();
        state
            .set_icon_type_override("file-text", Some(IconSource::BuiltIn))
            .unwrap();
        cx.notify();
    });
    assert_eq!(
        source(&state, "folder", cx),
        IconSource::Theme("Day".into())
    );
    assert_eq!(
        source(&state, "file-pdf", cx),
        IconSource::Theme("Other".into())
    );
    assert_eq!(source(&state, "file-text", cx), IconSource::BuiltIn);

    state.update(cx, |state, cx| {
        state.set_icon_base(IconSource::BuiltIn).unwrap();
        cx.notify();
    });
    cx.run_until_parked();
    let written = fs::read(app.dir.path.join("icons.toml")).unwrap();
    set_mode(&state, ThemePreference::Dark, cx);
    cx.run_until_parked();
    assert_eq!(source(&state, "folder", cx), IconSource::BuiltIn);
    assert_eq!(fs::read(app.dir.path.join("icons.toml")).unwrap(), written);

    state.update(cx, |state, cx| {
        state.clear_icon_base().unwrap();
        cx.notify();
    });
    assert_eq!(
        source(&state, "folder", cx),
        IconSource::Theme("Night".into())
    );
}

#[gpui::test]
fn a_missing_icon_theme_warns_and_keeps_the_colours(cx: &mut TestAppContext) {
    let app = Themed::new(
        "missing",
        "icons = \"theme:Later\"\n[light]\nbg = \"#EEF4FF\"\n",
    );
    let (main, state, cx) = app.open(cx);
    let warning = |cx: &mut VisualTestContext| {
        state.read_with(cx, |state, _| state.icon_theme_warning().map(str::to_owned))
    };
    assert_eq!(drawn_base(&state, cx), None);
    assert!(warning(cx).unwrap().contains("Later"));
    assert_eq!(cx.update(|_, cx| Theme::get(cx)).bg, rgb(0xEEF4FF));
    assert!(state.read_with(cx, |state, _| state.status_message.is_none()));

    // Also while the user's own base hides the icons of the theme.
    let settings = main.read_with(cx, |main, _| main.settings.clone());
    state.update(cx, |state, _| {
        state.set_icon_base(IconSource::BuiltIn).unwrap()
    });
    settings.update(cx, |view, cx| view.open(cx));
    cx.run_until_parked();
    assert!(warning(cx).is_some());
    assert!(cx.debug_bounds("color-theme-warning-0").is_some());

    // Installed since: found when the settings screen opens again.
    state.update(cx, |state, _| state.clear_icon_base().unwrap());
    Themed::install(&app.dir.path, "Later");
    settings.update(cx, |view, cx| view.close(cx));
    cx.run_until_parked();
    settings.update(cx, |view, cx| view.open(cx));
    cx.run_until_parked();
    assert_eq!(warning(cx), None);
    assert_eq!(drawn_base(&state, cx), icons_of("Later"));
}

#[gpui::test]
fn a_relative_icon_folder_counts_as_not_installed(cx: &mut TestAppContext) {
    let app = Themed::new("relative", "icons = \"theme:./Day\"\n");
    let (_, state, cx) = app.open(cx);
    assert_eq!(drawn_base(&state, cx), None);
    assert!(state.read_with(cx, |state, _| state.icon_theme_warning().is_some()));
}

#[gpui::test]
fn a_theme_without_icons_leaves_them_as_they_were(cx: &mut TestAppContext) {
    let app = Themed::new("no_icons", "[light]\n");
    let (_, state, cx) = app.open(cx);
    assert_eq!(drawn_base(&state, cx), None);
    assert!(state.read_with(cx, |state, _| state.icon_theme_warning().is_none()));
    assert!(!cx.painted().contains("PolychromeSprite"));
}

#[gpui::test]
fn the_from_theme_pill_is_chosen_by_pointer_and_keyboard(cx: &mut TestAppContext) {
    let app = Themed::new("pill", DAY_AND_NIGHT);
    let (main, state, cx) = app.open(cx);
    let chosen = |cx: &mut VisualTestContext| {
        state.read_with(cx, |state, _| state.icon_config.active.base.clone())
    };
    let choose_built_in = |cx: &mut VisualTestContext| {
        state.update(cx, |state, cx| {
            state.set_icon_base(IconSource::BuiltIn).unwrap();
            cx.notify();
        });
        cx.run_until_parked();
    };
    choose_built_in(cx);
    let settings = main.read_with(cx, |main, _| main.settings.clone());
    settings.update(cx, |view, cx| {
        view.open(cx);
        view.select_section(SettingsSectionId::Icons, cx);
    });
    cx.run_until_parked();

    let pill = cx.debug_bounds("icon-base-from-theme").unwrap();
    cx.simulate_click(pill.center(), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(chosen(cx), None);

    choose_built_in(cx);
    cx.update(|window, cx| settings.read(cx).focus_icon_base_from_theme(window));
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(chosen(cx), None);
}
