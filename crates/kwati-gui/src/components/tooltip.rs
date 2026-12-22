use gpui::{
    div, linear, prelude::*, px, Animation, AnimationExt, AnyView, App, Context, Pixels,
    SharedString, Window,
};

use crate::components::interactive::popup_entrance_metrics;
use crate::motion::{reduced_motion_active, INSTANT, QUICK};
use crate::theme::Theme;
use crate::tokens::{radius, space, Fonts, TextRole};

/// The widest a wrapping tooltip gets; it fits the narrowest window (`WINDOW_MIN_WIDTH`).
const WRAPPING_MAX_WIDTH: Pixels = px(480.);

/// A label shown while the pointer rests on an element; pass the result of [`Tooltip::text`]
/// or [`Tooltip::wrapping`] to `.tooltip(..)`.
pub struct Tooltip {
    text: SharedString,
    wraps: bool,
}

impl Tooltip {
    /// A label of one line.
    pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), false)
    }

    /// A text of any length, on as many lines as it needs.
    pub fn wrapping(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
        Self::build(text.into(), true)
    }

    fn build(text: SharedString, wraps: bool) -> impl Fn(&mut Window, &mut App) -> AnyView {
        move |_, cx| {
            cx.new(|_| Tooltip {
                text: text.clone(),
                wraps,
            })
            .into()
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let reduced = reduced_motion_active();
        let duration = if reduced { INSTANT } else { QUICK };

        div()
            .id("tooltip-chrome")
            .debug_selector(|| format!("tooltip: {}", self.text))
            .px(space::S8)
            .py(space::S4)
            .bg(theme.menu)
            .border_1()
            .border_color(theme.border)
            .rounded(radius::CONTROL)
            .shadow(theme.floating_shadow())
            .font_family(Fonts::get(cx).sans)
            .text_body()
            .text_color(theme.text)
            .map(|el| {
                if self.wraps {
                    el.max_w(WRAPPING_MAX_WIDTH).whitespace_normal()
                } else {
                    el.whitespace_nowrap()
                }
            })
            .child(self.text.clone())
            .with_animation(
                "tooltip-enter",
                Animation::new(duration).with_easing(linear),
                move |el, t| {
                    let (scale, opacity) = popup_entrance_metrics(t, reduced);
                    el.relative().top(px((1.0 - scale) * 10.0)).opacity(opacity)
                },
            )
    }
}
