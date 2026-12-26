use std::{env, thread};

use gpui::{actions, prelude::*, px, size, App, Application, Bounds, WindowBounds, WindowOptions};
use kwati_core::Location;
use kwati_gui::actions::{register_keybindings, resolve_initial_path};
use kwati_gui::components::{register_text_input_keybindings, Assets};
use kwati_gui::layout::{WINDOW_MIN_HEIGHT, WINDOW_MIN_WIDTH};
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::tokens::Fonts;
use kwati_gui::views::MainView;

actions!(app, [Quit]);

fn main() {
    let path_arg = env::args_os().nth(1);
    let initial_location = Location::Local(resolve_initial_path(path_arg.as_deref()));

    // Asks fontconfig while gpui starts, which takes longer.
    let fonts = thread::spawn(Fonts::system);

    Application::new()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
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
                        let app_state = cx.new(|cx| {
                            let mut state = AppState::load_native(initial_location.clone());
                            state.attach(cx);
                            state.reload_entries();
                            state
                        });
                        let state = app_state.read(cx);
                        let (preference, palettes) =
                            (state.settings.theme.mode, state.theme_palettes());
                        Theme::apply(preference, &palettes, window.appearance(), cx);
                        cx.new(|cx| MainView::new(app_state, window, cx))
                    },
                )
                .expect("failed to open main window");

            cx.activate(true);
        });
}
