use std::ffi::OsStr;
use std::{env, thread};

use gpui::{actions, prelude::*, px, size, App, Application, Bounds, WindowBounds, WindowOptions};
use kwati_core::{profiles_path, ConnectionProfiles, Location};
use kwati_gui::actions::{register_keybindings, resolve_initial_path};
use kwati_gui::components::{register_text_input_keybindings, Assets};
use kwati_gui::layout::{WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::tokens::Fonts;
use kwati_gui::views::MainView;
use kwati_gui::{diagnostics, hang, logging};

actions!(app, [Quit]);

/// The report for when no window opens to ask for it.
fn print_diagnostics() {
    let profiles = profiles_path()
        .and_then(|path| {
            ConnectionProfiles::load_from(&path)
                .inspect_err(|err| {
                    eprintln!("Saved servers are not hidden, cannot read them: {err}");
                })
                .ok()
        })
        .unwrap_or_default();
    let report = diagnostics::report(logging::default_path().as_deref(), &profiles.profiles);
    println!("{report}");
}

fn main() {
    let path_arg = env::args_os().nth(1);
    if path_arg.as_deref() == Some(OsStr::new("--diagnostics")) {
        print_diagnostics();
        return;
    }

    logging::init();
    log::info!("Kwatí {} started", diagnostics::version());
    thread::spawn(|| log::info!("{}", diagnostics::system_info().replace('\n', "; ")));

    let initial_location = Location::Local(resolve_initial_path(path_arg.as_deref()));

    // Asks fontconfig while gpui starts, which takes longer.
    let fonts = thread::spawn(Fonts::system);

    Application::new()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            hang::start(cx);
            register_keybindings(cx);
            register_text_input_keybindings(cx);
            cx.set_global(fonts.join().unwrap_or_default());

            let bounds = Bounds::centered(None, size(px(1024.0), px(720.0)), cx);

            let _window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT)),
                        ..Default::default()
                    },
                    |window, cx| {
                        diagnostics::record_display(window, cx);
                        let app_state = cx.new(|cx| {
                            let mut state = AppState::load_native(initial_location.clone());
                            state.attach(cx);
                            state.reload_entries();
                            state
                        });
                        let preference = app_state.read(cx).settings.theme;
                        Theme::apply(preference, window.appearance(), cx);
                        cx.new(|cx| MainView::new(app_state, window, cx))
                    },
                )
                .expect("failed to open main window");

            cx.activate(true);
        });

    log::logger().flush();
}
