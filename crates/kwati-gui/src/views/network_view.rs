//! Network mount indicator and banner (owned by guinet-worker for #34).
//!
//! Shows network status, timeouts, cancellation, and retry actions when browsing network shares.

use std::time::Instant;

use gpui::{
    div, prelude::*, px, relative, Context, Entity, MouseButton, MouseDownEvent, Subscription,
    Window,
};
use kwati_core::ConnectionState;

use crate::components::{animated_icon, icon, IconMotion, IconName};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker,
    MOUNT_INDETERMINATE_DELAY, QUICK,
};
pub use crate::state::is_network_location;
use crate::state::{AppState, NetworkMountStatus};
use crate::theme::Theme;
use crate::tokens::{radius, space, Fonts, TextRole};

pub const DEFAULT_NETWORK_TIMEOUT_SECS: u32 = 10;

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

pub struct NetworkView {
    pub app_state: Entity<AppState>,
    pub timeout_secs: u32,
    last_status: NetworkMountStatus,
    motion: MotionTracker<u8>,
    _state_sub: Subscription,
}

impl NetworkView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let timeout_secs = app_state.read(cx).list_timeout().as_secs().max(1) as u32;
        let state_sub = cx.observe(&app_state, |this, app_state, cx| {
            this.timeout_secs = app_state.read(cx).list_timeout().as_secs().max(1) as u32;
            cx.notify();
        });
        Self {
            app_state,
            timeout_secs,
            last_status: NetworkMountStatus::Disconnected,
            motion: MotionTracker::new(),
            _state_sub: state_sub,
        }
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
        let (
            status,
            current_loc,
            is_network,
            is_about_network,
            timeout_secs,
            connecting_since,
            reduced,
        ) = {
            let state = self.app_state.read(cx);
            (
                state.network_status,
                state.current_location.clone(),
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

        match status {
            NetworkMountStatus::Disconnected => {
                if is_network {
                    div()
                        .w_full()
                        .px(space::S12)
                        .py(space::S4)
                        .text_color(theme.text)
                        .text_body()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(animated_icon(IconName::Network, icon_motion, theme.text))
                        .child("Compartilhamento de rede")
                        .child(
                            div()
                                .text_data(&fonts)
                                .text_color(theme.text_muted)
                                .child(current_loc.path().to_string_lossy().to_string()),
                        )
                } else {
                    div()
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

                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_between()
                            .items_center()
                            .w_full()
                            .px(space::S12)
                            .py(space::S4)
                            .text_color(theme.text)
                            .text_body()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(space::S8)
                                    .child(animated_icon(
                                        if is_about_network {
                                            IconName::Network
                                        } else {
                                            IconName::Folder
                                        },
                                        icon_motion,
                                        theme.text,
                                    ))
                                    .child(text),
                            )
                            .child(
                                div()
                                    .id("network-connecting-cancel")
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
                    )
                    .when(show_indeterminate, |bar_parent| {
                        bar_parent.child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .bg(theme.border)
                                .relative()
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
                    div()
                        .w_full()
                        .px(space::S12)
                        .py(space::S4)
                        .text_color(theme.secondary)
                        .text_body()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(animated_icon(IconName::Check, icon_motion, theme.secondary))
                        .child("Conectado:")
                        .child(
                            div()
                                .text_data(&fonts)
                                .text_color(theme.text)
                                .child(current_loc.path().to_string_lossy().to_string()),
                        )
                } else {
                    div()
                }
            }
            NetworkMountStatus::TimedOut => div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .w_full()
                .px(space::S12)
                .py(space::S4)
                .text_color(theme.danger)
                .text_body()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(icon(IconName::Alert).text_color(theme.danger))
                        .child(text),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(
                            div()
                                .id("network-timeout-retry")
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
            NetworkMountStatus::MountBusy => div()
                .flex()
                .flex_row()
                .justify_between()
                .items_center()
                .w_full()
                .px(space::S12)
                .py(space::S4)
                .text_color(theme.warning)
                .text_body()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(icon(IconName::Alert).text_color(theme.warning))
                        .child(text),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(
                            div()
                                .id("network-busy-retry")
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
