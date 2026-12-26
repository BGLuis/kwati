//! Shared motion chrome primitives: press-scale/hover buttons, toggle switches, checkboxes, and modal cards.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, transparent_black, AnyElement, Div, ElementId, FocusHandle, Hsla,
    KeyDownEvent, MouseButton, Pixels, SharedString, Stateful, Styled, Window,
};

use crate::components::icon::{animated_icon_sized, icon, IconMotion, IconName};
use crate::motion::{
    color_lerp, lerp_f32, Curve, DIALOG_RISE_PX, DIALOG_START_SCALE, MENU_START_SCALE, PRESS_SCALE,
};
use crate::theme::Theme;
use crate::tokens::{radius, size, space, TextRole};

/// Wraps an inner control in a fixed-size slot so `0.93` press scaling never shifts siblings.
pub fn press_scaled_slot(slot_size: Pixels, press_t: f32, reduced: bool, inner: Div) -> Div {
    let scale = if reduced {
        1.0
    } else {
        lerp_f32(1.0, PRESS_SCALE, press_t.clamp(0.0, 1.0))
    };
    let inner_size = slot_size * scale;
    div()
        .size(slot_size)
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .child(inner.size(inner_size))
}

/// Computes the interpolated background for a chrome control transitioning into `surface_raised`.
#[inline]
pub fn hover_bg(rest: impl Into<Hsla>, hover_t: f32, theme: &Theme) -> Hsla {
    color_lerp(rest, theme.surface_raised, hover_t)
}

/// Computes the `1 px` focus ring border color blending `rest_border` toward `theme.accent`.
#[inline]
pub fn focus_ring_color(rest_border: impl Into<Hsla>, focus_t: f32, theme: &Theme) -> Hsla {
    color_lerp(rest_border, theme.accent, focus_t)
}

/// Renders an animated pill toggle switch (`36 x 20 px` track, `14 px` knob) driven by `slide_t` (`0.0..=1.0`).
pub fn animated_toggle_switch(
    id: impl Into<gpui::ElementId>,
    slide_t: f32,
    press_t: f32,
    theme: &Theme,
    reduced: bool,
) -> Stateful<Div> {
    const TRACK_W: f32 = 36.0;
    const TRACK_H: f32 = 20.0;
    const KNOB_SIZE: f32 = 14.0;
    const INSET: f32 = 2.0;

    let t = slide_t.clamp(0.0, 1.0);
    let knob_travel = TRACK_W - KNOB_SIZE - INSET * 2.0 - 2.0; // -2px border width
    let knob_x = if reduced {
        if t >= 0.5 {
            knob_travel
        } else {
            0.0
        }
    } else {
        lerp_f32(0.0, knob_travel, t)
    };
    let track_bg = color_lerp(theme.surface_raised, theme.accent, t);
    let track_border = color_lerp(theme.border_strong, theme.accent, t);
    let knob_scale_w = if reduced {
        KNOB_SIZE
    } else {
        KNOB_SIZE + 2.0 * press_t.clamp(0.0, 1.0)
    };
    let knob_left = if t > 0.5 && !reduced {
        (knob_x - (knob_scale_w - KNOB_SIZE)).max(0.0)
    } else {
        knob_x
    };

    div()
        .id(id)
        .w(px(TRACK_W))
        .h(px(TRACK_H))
        .rounded(px(TRACK_H * 0.5))
        .border_1()
        .border_color(track_border)
        .bg(track_bg)
        .p(px(INSET))
        .flex()
        .items_center()
        .cursor_pointer()
        .child(
            div()
                .relative()
                .left(px(knob_left))
                .w(px(knob_scale_w))
                .h(px(KNOB_SIZE))
                .rounded(px(KNOB_SIZE * 0.5))
                .bg(color_lerp(theme.text_muted, theme.on_accent, t)),
        )
}

/// Resolves the checkmark icon motion for a checkbox at normalized progress `check_t`.
#[inline]
pub fn checkbox_check_motion(check_t: f32, reduced: bool) -> Option<IconMotion> {
    let t = check_t.clamp(0.0, 1.0);
    if t > 0.02 {
        Some(if reduced {
            IconMotion::Rest
        } else {
            IconMotion::Draw(t)
        })
    } else {
        None
    }
}

/// Renders an animated `16 px` checkbox row with smooth fill and checkmark stroke draw-in.
pub fn animated_checkbox_row(
    id: impl Into<gpui::ElementId>,
    check_t: f32,
    label: &str,
    theme: &Theme,
    reduced: bool,
) -> Stateful<Div> {
    let t = check_t.clamp(0.0, 1.0);
    let border_col = color_lerp(theme.border_strong, theme.accent, t);
    let box_bg = color_lerp(theme.surface_raised, theme.accent, t);

    let check_child: Option<AnyElement> = checkbox_check_motion(t, reduced)
        .map(|motion| animated_icon_sized(IconName::Check, motion, size::ICON, theme.on_accent));

    div()
        .id(id)
        .flex()
        .items_center()
        .gap(space::S8)
        .cursor_pointer()
        .child(
            div()
                .size(size::ICON)
                .rounded(radius::PART)
                .border_1()
                .border_color(border_col)
                .bg(box_bg)
                .flex()
                .items_center()
                .justify_center()
                .children(check_child),
        )
        .child(
            div()
                .text_body()
                .text_color(theme.text_muted)
                .child(label.to_owned()),
        )
}

/// Applies the `DESIGN.md` dialog entrance (`28 px` rise + `0.72` scale + opacity) and returns
/// the faded backdrop scrim color.
pub fn modal_scrim_color(theme: &Theme, open_linear_t: f32) -> Hsla {
    let eased = Curve::EaseOut.sample(open_linear_t);
    let mut scrim = theme.scrim;
    scrim.a *= eased;
    scrim.into()
}

/// Wraps a modal card (`target_width`) with animated rise (`28 px`), scale (`0.72`), and opacity.
pub fn wrap_modal_card_entrance(
    card: AnyElement,
    target_width: Pixels,
    open_linear_t: f32,
    reduced: bool,
) -> Div {
    let t = open_linear_t.clamp(0.0, 1.0);
    let opacity = Curve::EaseOut.sample(t);
    if reduced || t >= 0.999 {
        return div().opacity(opacity).child(card);
    }
    let spring = Curve::Spring.sample(t);
    let dy = DIALOG_RISE_PX * (1.0 - spring);
    let scale = lerp_f32(DIALOG_START_SCALE, 1.0, spring).max(0.5);
    let visible_width = target_width * scale;

    div()
        .relative()
        .top(px(dy))
        .opacity(opacity)
        .flex()
        .justify_center()
        .child(
            div()
                .w(visible_width)
                .overflow_hidden()
                .flex()
                .justify_center()
                .child(div().w(target_width).flex_none().child(card)),
        )
}

/// Computes `(visible_scale, opacity)` for menu and tooltip entrance from [`MENU_START_SCALE`].
#[inline]
pub fn popup_entrance_metrics(t: f32, reduced: bool) -> (f32, f32) {
    let t = t.clamp(0.0, 1.0);
    let opacity = Curve::EaseOut.sample(t);
    let scale = if reduced {
        1.0
    } else {
        lerp_f32(MENU_START_SCALE, 1.0, Curve::Spring.sample(t)).max(0.5)
    };
    (scale, opacity)
}

/// Visual tone for [`ui_button`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiButtonTone {
    /// Primary dialog/action button (`accent` fill, `on_accent` text).
    Primary,
    /// Secondary bordered button (`surface_raised` fill, `border` outline, `text` label).
    Secondary,
    /// Borderless action button (`transparent` fill, `surface_raised` on hover, `text` label).
    Ghost,
    /// Destructive confirmation button (`danger` fill, `on_accent` text).
    Danger,
}

/// Cycles keyboard focus forward or backward through `handles`.
pub fn cycle_focus_handles(handles: &[FocusHandle], reverse: bool, window: &mut Window) {
    if handles.is_empty() {
        return;
    }
    let current = handles.iter().position(|h| h.is_focused(window));
    let next = match (current, reverse) {
        (Some(idx), false) => (idx + 1) % handles.len(),
        (Some(idx), true) => (idx + handles.len() - 1) % handles.len(),
        (None, false) => 0,
        (None, true) => handles.len() - 1,
    };
    handles[next].focus(window);
}

/// Renders a keyboard-accessible button aligned to `DESIGN.md` tokens and focus rules.
pub fn ui_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: UiButtonTone,
    focus_handle: &FocusHandle,
    focused: bool,
    theme: &Theme,
    on_activate: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let (bg, hover, fg, rest_border) = match tone {
        UiButtonTone::Primary => (theme.accent, theme.accent, theme.on_accent, theme.accent),
        UiButtonTone::Secondary => (theme.surface_raised, theme.border, theme.text, theme.border),
        UiButtonTone::Ghost => (
            transparent_black().into(),
            theme.surface_raised,
            theme.text,
            transparent_black().into(),
        ),
        UiButtonTone::Danger => (theme.danger, theme.danger, theme.on_accent, theme.danger),
    };
    let border_col = if focused {
        match tone {
            UiButtonTone::Primary | UiButtonTone::Danger => theme.text,
            UiButtonTone::Secondary | UiButtonTone::Ghost => theme.accent,
        }
    } else {
        rest_border
    };

    let activate = Rc::new(on_activate);
    let activate_key = activate.clone();

    div()
        .id(id)
        .track_focus(focus_handle)
        .h(px(26.))
        .px(space::S12)
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(border_col)
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .gap(space::S4)
        .text_body()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(label.into())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            activate(window, cx);
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                activate_key(window, cx);
            }
        })
}

/// Renders a keyboard-accessible `24 x 24 px` icon button with `1 px` accent focus ring.
pub fn ui_icon_button(
    id: impl Into<ElementId>,
    icon_name: IconName,
    icon_color: impl Into<Hsla>,
    focus_handle: &FocusHandle,
    focused: bool,
    theme: &Theme,
    on_activate: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let activate = Rc::new(on_activate);
    let activate_key = activate.clone();
    let hover_surface = theme.surface_raised;
    let border_col: Hsla = if focused {
        theme.accent.into()
    } else {
        transparent_black()
    };

    div()
        .id(id)
        .track_focus(focus_handle)
        .size(size::CONTROL)
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(border_col)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_surface))
        .child(icon(icon_name).text_color(icon_color))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            activate(window, cx);
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                activate_key(window, cx);
            }
        })
}

/// Renders a keyboard-accessible option pill for segmented/filter choices.
/// Uses `theme.text` on `theme.selection` to keep >= 4.5:1 contrast (`DESIGN.md`).
pub fn ui_option_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    focused: bool,
    focus_handle: &FocusHandle,
    theme: &Theme,
    on_activate: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let activate = Rc::new(on_activate);
    let activate_key = activate.clone();

    let bg = if selected {
        theme.selection
    } else {
        theme.surface_raised
    };
    let hover_bg = if selected {
        theme.selection
    } else {
        theme.border
    };
    let fg = if selected {
        theme.text
    } else {
        theme.text_muted
    };
    let border_col = if focused {
        if selected {
            theme.text
        } else {
            theme.accent
        }
    } else if selected {
        theme.accent
    } else {
        theme.border
    };

    div()
        .id(id)
        .track_focus(focus_handle)
        .px(space::S8)
        .py(space::S4)
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(border_col)
        .bg(bg)
        .text_label()
        .text_color(fg)
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(label.into())
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            activate(window, cx);
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                activate_key(window, cx);
            }
        })
}

/// [`ui_option_pill`] when the choice has no effect: dimmed, with no focus and no action.
pub fn ui_option_pill_disabled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let (bg, fg, border) = if selected {
        (theme.selection, theme.text, theme.accent)
    } else {
        (theme.surface_raised, theme.text_muted, theme.border)
    };
    div()
        .id(id)
        .px(space::S8)
        .py(space::S4)
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_label()
        .text_color(fg)
        .opacity(0.5)
        .child(label.into())
}

/// Wraps an [`animated_toggle_switch`] with a focus ring and `Enter`/`Space` keyboard activation.
#[allow(clippy::too_many_arguments)]
pub fn ui_toggle_control(
    id: impl Into<ElementId>,
    switch_id: impl Into<ElementId>,
    active: bool,
    slide_t: f32,
    press_t: f32,
    focus_handle: &FocusHandle,
    focused: bool,
    theme: &Theme,
    reduced: bool,
    on_toggle: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let toggle = Rc::new(on_toggle);
    let toggle_key = toggle.clone();
    let border_col: Hsla = if focused {
        theme.accent.into()
    } else {
        transparent_black()
    };

    div()
        .id(id)
        .track_focus(focus_handle)
        .px(space::S4)
        .py(space::S2)
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(border_col)
        .flex()
        .items_center()
        .gap(space::S8)
        .cursor_pointer()
        .child(
            div()
                .text_label()
                .text_color(if active { theme.text } else { theme.text_muted })
                .child(if active { "Ativado" } else { "Desativado" }),
        )
        .child(animated_toggle_switch(
            switch_id, slide_t, press_t, theme, reduced,
        ))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            cx.stop_propagation();
            toggle(window, cx);
        })
        .on_key_down(move |ev: &KeyDownEvent, window, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                cx.stop_propagation();
                toggle_key(window, cx);
            }
        })
}

/// Standard floating modal card container (`surface`, `1 px border`, `radius::PANEL`, shadow).
pub fn modal_card_shell(
    id: impl Into<ElementId>,
    width: Pixels,
    border_color: impl Into<Hsla>,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .w(width)
        .rounded(radius::PANEL)
        .bg(theme.surface)
        .border_1()
        .border_color(border_color)
        .shadow(theme.floating_shadow())
        .flex()
        .flex_col()
        .overflow_hidden()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}
