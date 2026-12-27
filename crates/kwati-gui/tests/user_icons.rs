//! The user's own icons: the library, the icons per extension, the sets, and the conversion of
//! presets (#251).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{px, size, AppContext as _, Entity, TestAppContext, VisualTestContext};

use kwati_core::{
    IconConfig, IconResolver, IconSource, Location, MotionPreference, ResolvedIcon, SearchHit,
};
use kwati_gui::motion::set_active_motion_preference;
use kwati_gui::state::{AppState, IconTarget};
use kwati_gui::views::settings_view::{SettingsSectionId, SettingsView};
use kwati_gui::views::MainView;

struct App {
    dir: PathBuf,
}

impl App {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "kwati_gui_user_icons_{name}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("workspace")).unwrap();
        fs::create_dir_all(dir.join("config")).unwrap();
        fs::write(dir.join("config/settings.toml"), "version = 1\n").unwrap();
        Self { dir }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.dir.join(relative)
    }

    fn png(&self, relative: &str, shade: u8) -> PathBuf {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([shade, 0, 0, 255]))
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        path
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
                let mut state = AppState::new(Location::Local(self.path("workspace")))
                    .with_icon_resolver(std::sync::Arc::new(IconResolver::with_base_paths(
                        Vec::new(),
                    )));
                state
                    .load_settings_from(&self.path("config/settings.toml"))
                    .unwrap();
                state
                    .load_icons_from(&self.path("config/icons.toml"))
                    .unwrap();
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
        settle(&state, cx);
        (main, state, cx)
    }

    fn config(&self) -> IconConfig {
        IconConfig::load_from(&self.path("config/icons.toml")).unwrap()
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Runs until the icon work, part of which runs on the thumbnail pool's own threads, is done.
fn settle(state: &Entity<AppState>, cx: &mut TestAppContext) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        if !state.read_with(cx, |state, _| state.icon_work_pending()) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "icon work never ended"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

fn close_window(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

fn open_icons(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Entity<SettingsView> {
    let settings = main.read_with(cx, |main, _| main.settings.clone());
    cx.update(|window, cx| {
        settings.update(cx, |view, cx| {
            view.open(cx);
            view.select_section(SettingsSectionId::Icons, cx);
            view.focus(window, cx);
        })
    });
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    settle(&state, cx);
    settings
}

fn library(state: &Entity<AppState>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
    state.read_with(cx, |state, _| state.icon_library.clone())
}

/// What is drawn for the file `name` of the type `type_key`.
fn drawn(
    state: &Entity<AppState>,
    type_key: &str,
    name: &str,
    cx: &mut VisualTestContext,
) -> IconSource {
    state.read_with(cx, |state, _| {
        let prefs = state.icon_preferences();
        let extension = prefs.extension_key(name);
        prefs.source_for(type_key, extension.as_deref()).clone()
    })
}

fn image(path: &Path) -> IconSource {
    IconSource::Image(path.to_path_buf())
}

const NEXT: &str = "tab";
const PREVIOUS: &str = "shift-tab";

/// Moves to the control `name` with Tab, the short way round: each step draws the whole section.
fn tab_to(settings: &Entity<SettingsView>, name: &str, step: &str, cx: &mut VisualTestContext) {
    for _ in 0..600 {
        let focused = cx.update(|window, cx| settings.read(cx).focused_control(window));
        if focused.as_deref() == Some(name) {
            return;
        }
        cx.simulate_keystrokes(step);
        cx.run_until_parked();
    }
    panic!("Tab never reached {name}");
}

#[gpui::test]
fn added_icons_are_copied_listed_and_reused(cx: &mut TestAppContext) {
    let app = App::new("add");
    let first = app.png("pictures/a/star.png", 1);
    let second = app.png("pictures/b/star.png", 2);
    let svg = app.path("pictures/shape.svg");
    fs::write(
        &svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><path d="M0 0h8v8z"/></svg>"#,
    )
    .unwrap();
    let text = app.path("pictures/notes.txt");
    fs::write(&text, "x").unwrap();
    let (main, state, cx) = app.open(cx);
    let settings = open_icons(&main, cx);

    settings.update(cx, |view, cx| {
        view.add_icons(vec![first.clone(), text, second, svg], None, cx)
    });
    settle(&state, cx);
    let added = library(&state, cx);
    assert_eq!(added.len(), 3);
    let notice = state.read_with(cx, |state, _| state.icon_notice.clone());
    assert!(notice.unwrap().contains("notes.txt"));
    assert!(cx.debug_bounds("icon-library-2").is_some());

    // One image for two types, without another file dialog.
    for type_key in ["file-pdf", "file-text"] {
        settings.update(cx, |view, cx| {
            view.open_icon_chooser(IconTarget::Type(type_key.into()), cx)
        });
        settle(&state, cx);
        assert!(cx.debug_bounds("icon-chooser").is_some());
        let copy = added[1].clone();
        settings.update(cx, |view, cx| view.choose_library_icon(copy, cx));
        settle(&state, cx);
        assert_eq!(drawn(&state, type_key, "a", cx), image(&added[1]));
    }

    // The originals are not needed any more, also after a restart.
    fs::remove_dir_all(app.path("pictures")).unwrap();
    close_window(cx);
    let (_, state, cx) = app.open(cx);
    assert_eq!(drawn(&state, "file-pdf", "a.pdf", cx), image(&added[1]));
    assert!(matches!(
        state.read_with(cx, |state, _| state.icon_resolver.resolve(
            &state.icon_preferences(),
            "file-pdf",
            16
        )),
        ResolvedIcon::Image { .. }
    ));
}

#[gpui::test]
fn removing_an_icon_in_use_asks_first(cx: &mut TestAppContext) {
    let app = App::new("remove");
    let used = app.png("used.png", 1);
    let unused = app.png("unused.png", 2);
    let (main, state, cx) = app.open(cx);
    let settings = open_icons(&main, cx);
    settings.update(cx, |view, cx| {
        view.add_icons(vec![used], Some(IconTarget::Extension("blend".into())), cx);
    });
    settle(&state, cx);
    settings.update(cx, |view, cx| view.add_icons(vec![unused], None, cx));
    settle(&state, cx);
    let [unused, used] = <[PathBuf; 2]>::try_from(library(&state, cx)).unwrap();
    settings.update(cx, |view, cx| view.save_icon_set("Kept", cx));
    settle(&state, cx);

    settings.update(cx, |view, cx| view.request_icon_removal(unused.clone(), cx));
    settle(&state, cx);
    assert!(!unused.exists());

    settings.update(cx, |view, cx| view.request_icon_removal(used.clone(), cx));
    settle(&state, cx);
    assert!(used.exists());
    assert!(cx.debug_bounds("icon-library-in-use").is_some());
    cx.simulate_keystrokes("escape");
    settle(&state, cx);
    assert!(cx.debug_bounds("icon-library-in-use").is_none());

    settings.update(cx, |view, cx| view.remove_library_icon(used.clone(), cx));
    settle(&state, cx);
    assert!(!used.exists());
    assert!(app.config().active.extensions.is_empty());
    assert_eq!(drawn(&state, "file", "a.blend", cx), IconSource::BuiltIn);
    let copy = app
        .path("config/icons/Kept")
        .join(used.file_name().unwrap());
    assert!(copy.is_file());
}

#[gpui::test]
fn an_extension_icon_shows_in_list_search_and_preview(cx: &mut TestAppContext) {
    let app = App::new("extension");
    for name in ["main.rs", "main.c"] {
        fs::write(app.path("workspace").join(name), "x").unwrap();
    }
    // Binary, so that the preview draws the icon of the file.
    fs::write(app.path("workspace/scene.blend"), [0_u8, 159, 146, 150]).unwrap();
    let picture = app.png("rs.png", 1);
    let (main, state, cx) = app.open(cx);
    state.update(cx, |state, cx| {
        for extension in ["rs", ".Blend"] {
            state
                .set_icon_extension_override(extension, Some(image(&picture)))
                .unwrap();
        }
        cx.notify();
    });
    settle(&state, cx);
    assert_eq!(app.config().active.extensions.len(), 2);
    assert_eq!(drawn(&state, "file-code", "main.rs", cx), image(&picture));
    assert_eq!(
        drawn(&state, "file-code", "main.c", cx),
        IconSource::BuiltIn
    );
    assert_eq!(drawn(&state, "file", "scene.blend", cx), image(&picture));

    let resolver = state.read_with(cx, |state, _| state.icon_resolver.clone());
    let asked = |type_key: &str, extension: &str, size: u16| {
        let request = (type_key.to_owned(), Some(extension.to_owned()), size);
        resolver.requested().contains(&request)
    };
    assert!(asked("file-code", "rs", 16), "list");
    assert!(asked("file", "blend", 16), "list, unknown extension");

    state.update(cx, |state, cx| {
        state.panels.preview_open = true;
        state
            .selection
            .select(Location::Local(app.path("workspace/scene.blend")));
        cx.notify();
    });
    settle(&state, cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    settle(&state, cx);
    let preview_asked = state.read_with(cx, |state, _| {
        state
            .icon_resolver
            .requested()
            .iter()
            .any(|(_, extension, size)| extension.as_deref() == Some("blend") && *size == 64)
    });
    assert!(preview_asked, "preview");

    // Search draws at the same size as the list, so it is asked of the painted result alone.
    state.update(cx, |state, cx| {
        state.selection.clear();
        cx.notify();
    });
    let search = main.read_with(cx, |main, _| main.search.clone());
    let before = state.read_with(cx, |state, _| state.icon_resolver.requested());
    assert!(!before
        .iter()
        .any(|(_, extension, _)| extension.as_deref() == Some("tar.gz")));
    state.update(cx, |state, cx| {
        state
            .set_icon_extension_override("tar.gz", Some(image(&picture)))
            .unwrap();
        cx.notify();
    });
    search.update(cx, |search, cx| {
        search.is_active = true;
        search.results = vec![SearchHit {
            path: app.path("workspace/deep/old.tar.gz"),
            score: 1,
        }];
        cx.notify();
    });
    settle(&state, cx);
    assert!(asked("file-archive", "tar.gz", 16), "search");
}

#[gpui::test]
fn every_new_control_works_with_the_keyboard(cx: &mut TestAppContext) {
    let app = App::new("keyboard");
    let picture = app.png("star.png", 1);
    let (main, state, cx) = app.open(cx);
    let settings = open_icons(&main, cx);
    settings.update(cx, |view, cx| view.add_icons(vec![picture], None, cx));
    settle(&state, cx);
    let copy = library(&state, cx).remove(0);

    // An extension: typed, then its icon chosen from the library.
    let input = settings.read_with(cx, |view, _| view.extension_input().clone());
    input.update(cx, |input, cx| input.set_text(".blend", cx));
    tab_to(&settings, "ExtensionAdd", PREVIOUS, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    tab_to(&settings, "ChooserImage(0)", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert_eq!(drawn(&state, "file", "a.blend", cx), image(&copy));

    for (control, expected) in [
        ("ExtensionBuiltIn(\"blend\")", IconSource::BuiltIn),
        ("ExtensionImage(\"blend\")", IconSource::BuiltIn),
    ] {
        tab_to(&settings, control, NEXT, cx);
        cx.simulate_keystrokes("space");
        settle(&state, cx);
        assert_eq!(drawn(&state, "file", "a.blend", cx), expected);
    }
    tab_to(&settings, "ChooserCancel", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    settings.update(cx, |view, cx| {
        view.open_icon_chooser(IconTarget::Extension("blend".into()), cx)
    });
    settle(&state, cx);
    tab_to(&settings, "ExtensionRemove(\"blend\")", PREVIOUS, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert!(app.config().active.extensions.is_empty());
    assert!(cx.debug_bounds("icon-chooser").is_none());

    // Sets: save, use, load, rename, delete.
    let name = settings.read_with(cx, |view, _| view.set_name_input().clone());
    name.update(cx, |input, cx| input.set_text("Mine", cx));
    tab_to(&settings, "SetSave", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    tab_to(&settings, "SetUse(\"Mine\")", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert_eq!(app.config().selected_set.as_deref(), Some("Mine"));
    tab_to(&settings, "SetLoad(\"Mine\")", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    tab_to(&settings, "SetRename(\"Mine\")", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    let rename = settings.read_with(cx, |view, _| view.set_rename_input().clone());
    rename.update(cx, |input, cx| input.set_text("Home", cx));
    tab_to(&settings, "SetRenameConfirm", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert_eq!(app.config().selected_set.as_deref(), Some("Home"));
    tab_to(&settings, "SetDelete(\"Home\")", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert!(app.path("config/icons/Home").is_dir());
    tab_to(&settings, "SetDeleteConfirm", NEXT, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert!(!app.path("config/icons/Home").exists());
    assert_eq!(app.config().selected_set, None);

    // The library: removing the last image, which nothing uses by now.
    tab_to(&settings, "LibraryRemove(0)", PREVIOUS, cx);
    cx.simulate_keystrokes("enter");
    settle(&state, cx);
    assert!(library(&state, cx).is_empty());
}

#[gpui::test]
fn sets_lie_below_the_users_choices_and_above_each_other(cx: &mut TestAppContext) {
    let app = App::new("layers");
    let mine = app.png("mine.png", 1);
    let selected = app.png("config/icons/sel/a.png", 2);
    let themed = app.png("config/icons/night/b.png", 3);
    fs::write(
        app.path("config/icons/sel/set.toml"),
        "[types]\nfile-pdf = { image = \"a.png\" }\n",
    )
    .unwrap();
    fs::write(
        app.path("config/icons/night/set.toml"),
        "[types]\nfile-pdf = { image = \"b.png\" }\nfile-text = { image = \"b.png\" }\n",
    )
    .unwrap();
    fs::create_dir_all(app.path("config/themes")).unwrap();
    fs::write(
        app.path("config/themes/mine.toml"),
        "[light]\nicons = { set = \"night\" }\n[dark]\nicons = { set = \"gone\" }\n",
    )
    .unwrap();
    fs::write(
        app.path("config/settings.toml"),
        "theme = { name = \"mine\", mode = \"light\" }\n",
    )
    .unwrap();
    let (main, state, cx) = app.open(cx);
    assert_eq!(drawn(&state, "file-pdf", "a.pdf", cx), image(&themed));

    let settings = open_icons(&main, cx);
    settings.update(cx, |view, cx| view.select_icon_set(Some("sel".into()), cx));
    settle(&state, cx);
    assert_eq!(drawn(&state, "file-pdf", "a.pdf", cx), image(&selected));
    assert_eq!(drawn(&state, "file-text", "a.txt", cx), image(&themed));

    state.update(cx, |state, cx| {
        state
            .set_icon_type_override("file-pdf", Some(image(&mine)))
            .unwrap();
        cx.notify();
    });
    settle(&state, cx);
    assert_eq!(drawn(&state, "file-pdf", "a.pdf", cx), image(&mine));

    state.update(cx, |state, cx| {
        state
            .update_settings(|settings| {
                settings.theme.mode = kwati_core::ThemePreference::Dark;
                Ok(())
            })
            .unwrap();
        cx.notify();
    });
    settle(&state, cx);
    assert_eq!(drawn(&state, "file-text", "a.txt", cx), IconSource::BuiltIn);
    assert!(state.read_with(cx, |state, _| state
        .icon_theme_warning()
        .is_some_and(|warning| warning.contains("gone"))));

    // A selected set that breaks is skipped, with a warning.
    fs::write(app.path("config/icons/sel/set.toml"), "[types").unwrap();
    state.update(cx, |state, cx| state.refresh_icons(cx));
    settle(&state, cx);
    assert!(state.read_with(cx, |state, _| state
        .icon_set_warning()
        .is_some_and(|warning| warning.contains("sel"))));
    assert!(cx.debug_bounds("icon-set-1").is_some());
}

const PRESETS: &str = "base = \"built-in\"\n[types]\nfile-pdf = \"built-in\"\n\
                       [presets.\"Work/2\".types]\nfile-pdf = { image = \"pics/a.png\" }\n\
                       [presets.Home]\nbase = \"theme:Day\"\n";

#[gpui::test]
fn presets_become_sets_off_the_ui_thread(cx: &mut TestAppContext) {
    let app = App::new("convert");
    fs::write(app.path("config/icons.toml"), PRESETS).unwrap();
    let before = app.config();
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(app.path("workspace")));
        state
            .load_icons_from(&app.path("config/icons.toml"))
            .unwrap();
        state.attach(cx);
        // Nothing was written by the call itself.
        assert!(!app.path("config/icons").exists());
        assert!(!app.path("config/icons.toml.bak").exists());
        state
    });
    settle(&state, cx);

    let after = app.config();
    assert_eq!(after.active, before.active);
    assert!(after.presets.is_empty());
    assert_eq!(
        fs::read_to_string(app.path("config/icons.toml.bak")).unwrap(),
        PRESETS
    );
    for (id, name) in [("Home", "Home"), ("Work_2", "Work/2")] {
        let set = kwati_core::load_icon_set(&app.path("config/icons"), id);
        assert_eq!(set.name(), name);
    }
    state.update(cx, |state, cx| {
        state.load_icon_set_choices("Home".into(), cx)
    });
    settle(&state, cx);
    assert_eq!(app.config().active.base, before.presets["Home"].base);
}

#[gpui::test]
fn a_conversion_that_fails_keeps_the_presets(cx: &mut TestAppContext) {
    let app = App::new("convert_fails");
    fs::write(app.path("config/icons.toml"), PRESETS).unwrap();
    fs::write(app.path("config/icons"), "in the way").unwrap();
    let (_, state, cx) = app.open(cx);
    assert!(state.read_with(cx, |state, _| state.status_message.is_some()));
    assert_eq!(app.config().presets.len(), 2);
    // A later change writes them out again.
    state.update(cx, |state, _| {
        state.set_icon_base(IconSource::BuiltIn).unwrap()
    });
    settle(&state, cx);
    assert_eq!(app.config().presets.len(), 2);
}
