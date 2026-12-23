//! Network mount indicator and banner (owned by guinet-worker for #34).
//!
//! Shows network status, timeouts, cancellation, and retry actions when browsing network shares.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    canvas, div, point, prelude::*, px, relative, App, Context, Entity, MouseButton,
    MouseDownEvent, Pixels, SharedString, Subscription, Window,
};
use kwati_core::{ConnectionState, Location};

use crate::components::{animated_icon, icon, Ellipsize, IconMotion, IconName, Tooltip};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker,
    MOUNT_INDETERMINATE_DELAY, QUICK,
};
pub use crate::state::is_network_location;
use crate::state::{AppState, NetworkMountStatus};
use crate::theme::Theme;
use crate::tokens::{radius, space, Fonts, TextRole};
use crate::views::list_view::fit_two_line_label;

pub const DEFAULT_NETWORK_TIMEOUT_SECS: u32 = 10;
/// The same in every status, so a change of status moves nothing. Fits two lines of text, or
/// one above the progress bar: the texts of `Connecting` need no more in the narrowest window.
pub const ROW_HEIGHT: Pixels = px(36.);
const TEXT_LINE_HEIGHT: Pixels = px(16.);

/// What the banner says about a folder that is being opened or could not be. A folder not known
/// to be on the network may be on any slow disk, so its text does not mention one.
pub fn banner_text(
    status: NetworkMountStatus,
    is_about_network: bool,
    timeout_secs: u32,
) -> Option<String> {
    let text = match (status, is_about_network) {
        (NetworkMountStatus::Connecting, true) => "Conectando ao compartilhamento de rede…",
        (NetworkMountStatus::Connecting, false) => "Aguardando a pasta responder…",
        (NetworkMountStatus::TimedOut, true) => {
            return Some(format!(
                "Tempo limite de conexão de rede esgotado ({timeout_secs} s). Montagem lenta ou sem resposta."
            ))
        }
        (NetworkMountStatus::TimedOut, false) => {
            "A pasta não respondeu a tempo. Disco ou montagem sem resposta."
        }
        (NetworkMountStatus::MountBusy, true) => {
            "Montagem de rede ocupada. Aguardando resposta do servidor…"
        }
        (NetworkMountStatus::MountBusy, false) => {
            "A pasta está ocupada ou não respondeu a leituras anteriores."
        }
        (NetworkMountStatus::Connected | NetworkMountStatus::Disconnected, _) => return None,
    };
    Some(text.to_owned())
}

/// Whether the row has a place of its own above the listing. Settled when a folder comes on
/// screen: the volume of that folder may be found, or change, later, and the rows under the
/// pointer must not move then.
struct Slot {
    folder: Location,
    listed_rows: bool,
    is_reserved: bool,
}

impl Slot {
    fn new(state: &AppState) -> Self {
        Self {
            folder: state.current_location.clone(),
            listed_rows: !state.entries.is_empty(),
            is_reserved: state.is_current_network_location(),
        }
    }

    fn follow(&mut self, state: &AppState) {
        let has_something_in_place = self.listed_rows || is_report(state.network_status);
        let is_settled = self.folder == state.current_location && has_something_in_place;
        let is_reserved = self.is_reserved;
        *self = Self::new(state);
        if is_settled {
            self.is_reserved = is_reserved;
        }
    }
}

/// Whether `status` is about a read that is pending or failed, and not about the folder on
/// screen.
fn is_report(status: NetworkMountStatus) -> bool {
    match status {
        NetworkMountStatus::Connecting
        | NetworkMountStatus::TimedOut
        | NetworkMountStatus::MountBusy => true,
        NetworkMountStatus::Connected | NetworkMountStatus::Disconnected => false,
    }
}

/// A report as it was last drawn, kept because the row is drawn again on every frame of the
/// progress bar.
struct FittedReport {
    text: SharedString,
    width: Pixels,
    lines: (SharedString, Option<SharedString>),
}

pub struct NetworkView {
    pub app_state: Entity<AppState>,
    pub timeout_secs: u32,
    last_status: NetworkMountStatus,
    motion: MotionTracker<u8>,
    slot: Slot,
    fitted_report: Rc<RefCell<Option<FittedReport>>>,
    _state_sub: Subscription,
}

impl NetworkView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let timeout_secs = app_state.read(cx).list_timeout().as_secs().max(1) as u32;
        let state_sub = cx.observe(&app_state, |this, app_state, cx| {
            let state = app_state.read(cx);
            this.timeout_secs = state.list_timeout().as_secs().max(1) as u32;
            this.slot.follow(state);
            cx.notify();
        });
        let slot = Slot::new(app_state.read(cx));
        Self {
            app_state,
            timeout_secs,
            last_status: NetworkMountStatus::Disconnected,
            motion: MotionTracker::new(),
            slot,
            fitted_report: Rc::default(),
            _state_sub: state_sub,
        }
    }

    /// Whether the row takes [`ROW_HEIGHT`] above the listing, whatever it shows.
    pub fn is_above_listing(&self, cx: &App) -> bool {
        self.slot.is_reserved && !self.app_state.read(cx).trash_active
    }

    /// Whether the row is to be drawn over the listing, or over the trash.
    pub fn is_over_listing(&self, cx: &App) -> bool {
        !self.is_above_listing(cx) && is_report(self.app_state.read(cx).network_status)
    }

    /// Whether the row stays until the user answers it, so that nothing may be left under it.
    pub fn awaits_answer(&self, cx: &App) -> bool {
        matches!(
            self.app_state.read(cx).network_status,
            NetworkMountStatus::TimedOut | NetworkMountStatus::MountBusy
        )
    }

    /// The lines of the last report drawn.
    pub fn report_lines(&self) -> Option<(SharedString, Option<SharedString>)> {
        let fitted = self.fitted_report.borrow();
        fitted.as_ref().map(|report| report.lines.clone())
    }

    /// Long reports go to a second line in a narrow window, as the row cannot grow. What does not
    /// fit there either is in the tooltip.
    fn report_text(&self, text: String, cx: &mut Context<Self>) -> impl IntoElement {
        let text = SharedString::from(text);
        let fitted_report = Rc::clone(&self.fitted_report);
        div()
            // Named after the text, so that a new one closes the tooltip still showing the old.
            .id(text.clone())
            .debug_selector(|| "network-report".into())
            .flex_1()
            .min_w_0()
            .h(TEXT_LINE_HEIGHT * 2.)
            .tooltip(Tooltip::wrapping(text.clone()))
            // An open tooltip only closes on the next frame.
            .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
            .child(
                canvas(
                    move |bounds, window, _| {
                        let style = window.text_style();
                        let font_size = style.font_size.to_pixels(window.rem_size());
                        let mut fitted = fitted_report.borrow_mut();
                        let width = bounds.size.width;
                        if !fitted
                            .as_ref()
                            .is_some_and(|last| last.text == text && last.width == width)
                        {
                            let (first, second) =
                                fit_two_line_label(&text, width, style.font(), font_size, window);
                            *fitted = Some(FittedReport {
                                text,
                                width,
                                lines: (first.into(), second.map(Into::into)),
                            });
                        }
                        let lines = fitted.as_ref().map(|report| report.lines.clone());
                        lines
                            .into_iter()
                            .flat_map(|(first, second)| [Some(first), second])
                            .flatten()
                            .map(|line| {
                                let run = style.to_run(line.len());
                                window
                                    .text_system()
                                    .shape_line(line, font_size, &[run], None)
                            })
                            .collect::<Vec<_>>()
                    },
                    |bounds, lines, window, cx| {
                        let height = TEXT_LINE_HEIGHT * lines.len() as f32;
                        let mut top = bounds.center().y - height / 2.;
                        for line in lines {
                            line.paint(point(bounds.left(), top), TEXT_LINE_HEIGHT, window, cx)
                                .ok();
                            top += TEXT_LINE_HEIGHT;
                        }
                    },
                )
                .size_full(),
            )
    }

    /// Returns the effective listing timeout in seconds from `AppState`.
    pub fn effective_timeout_secs(&self, state: &AppState) -> u32 {
        state.list_timeout().as_secs().max(1) as u32
    }

    /// Updates the configured network timeout in seconds (without requiring a restart).
    pub fn set_timeout_secs(&mut self, timeout: u32) {
        self.timeout_secs = timeout.max(1);
    }

    /// Applies timeout from settings.
    pub fn apply_settings_timeout(&mut self, timeout: u32) {
        self.set_timeout_secs(timeout);
    }

    /// Triggers a retry of the network mount connection or read.
    pub fn retry(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, _cx| {
            if state.is_remote()
                && !matches!(state.remote_state(), Some(ConnectionState::Connected))
            {
                state.reconnect_current();
            } else {
                state.refresh_current();
            }
        });
        cx.notify();
    }

    /// Cancels an in-progress or timed-out read or connection.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, _cx| {
            let message = if state.is_banner_about_network() {
                "Operação de rede cancelada"
            } else {
                "Leitura da pasta cancelada"
            };
            state.cancel_connect();
            state.cancel_load();
            state.set_status(message);
        });
        cx.notify();
    }

    /// Marks the network status as TimedOut.
    pub fn handle_read_timeout(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, _cx| {
            state.network_status = NetworkMountStatus::TimedOut;
        });
        cx.notify();
    }

    /// Marks the network status as MountBusy.
    pub fn handle_mount_busy(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, _cx| {
            state.network_status = NetworkMountStatus::MountBusy;
        });
        cx.notify();
    }

    /// Marks the network status as Connected.
    pub fn handle_connected(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, _cx| {
            state.network_status = NetworkMountStatus::Connected;
        });
        cx.notify();
    }

    fn on_retry(&mut self, _: &MouseDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.retry(cx);
    }

    fn on_cancel(&mut self, _: &MouseDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        self.cancel(cx);
    }
}

impl Render for NetworkView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let now = Instant::now();
        let (status, path, is_network, is_about_network, timeout_secs, connecting_since, reduced) = {
            let state = self.app_state.read(cx);
            (
                state.network_status,
                SharedString::from(state.current_location.path().to_string_lossy().into_owned()),
                state.is_current_network_location(),
                state.is_banner_about_network(),
                self.effective_timeout_secs(state),
                state.connecting_since,
                is_reduced_motion(state.settings.motion_preference),
            )
        };
        self.timeout_secs = timeout_secs;
        let text = banner_text(status, is_about_network, timeout_secs).unwrap_or_default();

        if status != self.last_status {
            self.last_status = status;
            self.motion
                .trigger_pulse(0, QUICK, MotionKind::MovementOrScale, now);
        }

        let icon_motion = self
            .motion
            .pulse_progress(&0, now, reduced)
            .map_or(IconMotion::Rest, |t| {
                IconMotion::Draw(Curve::EaseOut.sample(t))
            });

        let show_indeterminate = status == NetworkMountStatus::Connecting
            && connecting_since.is_some_and(|start| {
                now.saturating_duration_since(start) >= MOUNT_INDETERMINATE_DELAY
            });

        let animating =
            status == NetworkMountStatus::Connecting || self.motion.has_active(now, reduced);
        request_frame_if_active(animating, window);

        let row = div()
            .debug_selector(|| "network-row".into())
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(ROW_HEIGHT)
            .px(space::S8);

        match status {
            NetworkMountStatus::Disconnected => {
                if is_network {
                    row.text_color(theme.text)
                        .text_body()
                        .gap(space::S8)
                        .child(animated_icon(IconName::Network, icon_motion, theme.text))
                        .child("Compartilhamento de rede")
                        .child(
                            div()
                                .id("network-path")
                                .flex_1()
                                .ellipsize()
                                .tooltip(Tooltip::wrapping(path.clone()))
                                .text_data(&fonts)
                                .text_color(theme.text_muted)
                                .child(path),
                        )
                } else {
                    row
                }
            }
            NetworkMountStatus::Connecting => {
                let elapsed_secs = connecting_since.map_or(0.0, |start| {
                    now.saturating_duration_since(start).as_secs_f32()
                });
                let sweep_pos = if reduced {
                    0.35
                } else {
                    ((elapsed_secs * 1.15) % 1.4) - 0.35
                };
                let left_frac = sweep_pos.clamp(0.0, 0.7);
                let width_frac = (sweep_pos + 0.35).min(1.0) - left_frac;

                row.gap(space::S8)
                    .text_color(theme.text)
                    .text_body()
                    .child(animated_icon(
                        if is_about_network {
                            IconName::Network
                        } else {
                            IconName::Folder
                        },
                        icon_motion,
                        theme.text,
                    ))
                    .child(self.report_text(text, cx))
                    .child(
                        div()
                            .id("network-connecting-cancel")
                            .debug_selector(|| "network-connecting-cancel".into())
                            .flex_shrink_0()
                            .px(space::S8)
                            .py(space::S2)
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.surface)
                            .hover(|s| s.bg(theme.border))
                            .text_label()
                            .text_color(theme.text)
                            .cursor_pointer()
                            .child("Cancelar")
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_cancel)),
                    )
                    .when(show_indeterminate, |row| {
                        row.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left(space::S8)
                                .right(space::S8)
                                .h(px(4.))
                                .bg(theme.border)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .bottom_0()
                                        .left(relative(left_frac))
                                        .w(relative(width_frac.max(0.08)))
                                        .bg(theme.accent),
                                ),
                        )
                    })
            }
            NetworkMountStatus::Connected => {
                if is_network {
                    row.text_color(theme.secondary)
                        .text_body()
                        .gap(space::S8)
                        .child(animated_icon(IconName::Check, icon_motion, theme.secondary))
                        .child("Conectado:")
                        .child(
                            div()
                                .id("network-path")
                                .flex_1()
                                .ellipsize()
                                .tooltip(Tooltip::wrapping(path.clone()))
                                .text_data(&fonts)
                                .text_color(theme.text)
                                .child(path),
                        )
                } else {
                    row
                }
            }
            NetworkMountStatus::TimedOut => row
                .gap(space::S8)
                .text_color(theme.danger)
                .text_body()
                .child(icon(IconName::Alert).text_color(theme.danger))
                .child(self.report_text(text, cx))
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(space::S8)
                        .child(
                            div()
                                .id("network-timeout-retry")
                                .debug_selector(|| "network-timeout-retry".into())
                                .px(space::S8)
                                .py(space::S2)
                                .rounded(radius::CONTROL)
                                .bg(theme.accent)
                                .text_label()
                                .text_color(theme.on_accent)
                                .cursor_pointer()
                                .child("Tentar novamente")
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_retry)),
                        )
                        .child(
                            div()
                                .id("network-timeout-cancel")
                                .debug_selector(|| "network-timeout-cancel".into())
                                .px(space::S8)
                                .py(space::S2)
                                .rounded(radius::CONTROL)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.surface)
                                .hover(|s| s.bg(theme.border))
                                .text_label()
                                .text_color(theme.text)
                                .cursor_pointer()
                                .child("Cancelar")
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_cancel)),
                        ),
                ),
            NetworkMountStatus::MountBusy => row
                .gap(space::S8)
                .text_color(theme.warning)
                .text_body()
                .child(icon(IconName::Alert).text_color(theme.warning))
                .child(self.report_text(text, cx))
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(space::S8)
                        .child(
                            div()
                                .id("network-busy-retry")
                                .debug_selector(|| "network-busy-retry".into())
                                .px(space::S8)
                                .py(space::S2)
                                .rounded(radius::CONTROL)
                                .bg(theme.accent)
                                .text_label()
                                .text_color(theme.on_accent)
                                .cursor_pointer()
                                .child("Tentar novamente")
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_retry)),
                        )
                        .child(
                            div()
                                .id("network-busy-cancel")
                                .debug_selector(|| "network-busy-cancel".into())
                                .px(space::S8)
                                .py(space::S2)
                                .rounded(radius::CONTROL)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.surface)
                                .hover(|s| s.bg(theme.border))
                                .text_label()
                                .text_color(theme.text)
                                .cursor_pointer()
                                .child("Cancelar")
                                .on_mouse_down(MouseButton::Left, cx.listener(Self::on_cancel)),
                        ),
                ),
        }
    }
}
