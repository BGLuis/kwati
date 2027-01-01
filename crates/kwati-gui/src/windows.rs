//! The windows beside the explorer, each of which is open at most once.

use gpui::{
    prelude::*, px, size, App, Bounds, Entity, Global, Pixels, Size, WindowBounds, WindowHandle,
    WindowKind, WindowOptions,
};

use crate::state::AppState;
use crate::views::{MainView, SettingsView};

/// The app id of every window, by which desktops group them. gpui does not ask Wayland to
/// activate a window that has none.
pub const APP_ID: &str = "kwati";

const SETTINGS_SIZE: Size<Pixels> = size(px(760.), px(660.));
const SETTINGS_MIN_SIZE: Size<Pixels> = size(px(520.), px(420.));

/// Observe it as a global to learn when one of its windows opens or closes.
#[derive(Default)]
pub struct WindowRegistry {
    settings: Option<WindowHandle<SettingsView>>,
}

impl Global for WindowRegistry {}

impl WindowRegistry {
    pub fn settings(cx: &App) -> Option<WindowHandle<SettingsView>> {
        cx.try_global::<Self>()?.settings
    }

    pub fn explorer(cx: &App) -> Option<WindowHandle<MainView>> {
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast())
    }

    /// Opens the Settings window, or brings it to the front when it is open already.
    pub fn open_settings(app_state: Entity<AppState>, cx: &mut App) -> Result<(), String> {
        if let Some(settings) = Self::settings(cx) {
            let activated = settings.update(cx, |_, window, _| window.activate_window());
            if activated.is_ok() {
                return Ok(());
            }
        }

        let bounds = Bounds::centered(None, SETTINGS_SIZE, cx);
        let settings = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(SETTINGS_MIN_SIZE),
                    kind: WindowKind::Normal,
                    app_id: Some(APP_ID.into()),
                    ..Default::default()
                },
                |window, cx| {
                    // Wayland ignores the title in the options.
                    window.set_window_title("Configurações");
                    let view = cx.new(|cx| SettingsView::new(app_state, cx));
                    view.read(cx).focus_handle.focus(window);
                    view
                },
            )
            .map_err(|err| format!("Não foi possível abrir as configurações: {err}"))?;

        if !cx.has_global::<Self>() {
            // A window being updated cannot be closed, and the Settings window may be the one.
            cx.on_window_closed(|cx| cx.defer(Self::on_window_closed))
                .detach();
        }
        cx.default_global::<Self>().settings = Some(settings);
        Ok(())
    }

    fn on_window_closed(cx: &mut App) {
        let Some(settings) = Self::settings(cx) else {
            return;
        };
        if !cx.windows().contains(&settings.into()) {
            cx.update_global(|registry: &mut Self, _| registry.settings = None);
        } else if Self::explorer(cx).is_none() {
            // The application ends with its last window, which must be an explorer.
            let _ = settings.update(cx, |_, window, _| window.remove_window());
        }
    }
}
