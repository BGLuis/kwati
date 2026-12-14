//! Clickable segments of the header's path bar (#151).

use std::ops::Range;
use std::path::{Component, Path};

use gpui::{
    canvas, div, point, prelude::*, px, AnyElement, Bounds, Context, CursorStyle, FontWeight,
    MouseButton, Pixels, SharedString, TextRun, Window,
};
use kwati_core::Location;

use crate::components::{animated_icon_sized, Ellipsize, IconMotion, IconName};
use crate::theme::Theme;
use crate::tokens::{radius, size, space, TextRole, BODY_SIZE};
use crate::views::header_view::{HeaderView, HeaderViewEvent};

const SEPARATOR_SLOT: Pixels = size::ICON;
const SEPARATOR_ICON: Pixels = px(12.);
/// Kept empty after the last segment, so a full bar can still be clicked to type a path.
const FREE_AREA: Pixels = size::ICON;
const OVERFLOW_LABEL: &str = "…";

/// One part of the path shown in the path bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathSegment {
    pub label: SharedString,
    /// Where a click goes. `None` for the folder already shown and for the trash.
    pub target: Option<Location>,
    pub is_home: bool,
}

/// Splits `location` into segments, outermost first. `home` is shown as `Início` and hides the
/// folders above it; it only applies to local locations.
pub fn path_segments(
    location: &Location,
    trash_active: bool,
    home: Option<&Path>,
) -> Vec<PathSegment> {
    if trash_active {
        return vec![PathSegment {
            label: "Lixeira".into(),
            target: None,
            is_home: false,
        }];
    }
    let home = match location {
        // A home at the root (some containers) would rename every path.
        Location::Local(_) => home.filter(|home| home.parent().is_some()),
        Location::Remote { .. } => None,
    };

    let mut segments = Vec::new();
    let mut next = Some(location.clone());
    while let Some(current) = next.filter(|current| !current.path().as_os_str().is_empty()) {
        let is_home = home == Some(current.path());
        next = if is_home { None } else { current.parent() };
        segments.push(PathSegment {
            label: if is_home {
                "Início".into()
            } else {
                segment_label(current.path())
            },
            target: (!segments.is_empty()).then_some(current),
            is_home,
        });
    }
    segments.reverse();
    segments
}

fn segment_label(path: &Path) -> SharedString {
    let name = match path.components().next_back() {
        Some(part @ (Component::Normal(_) | Component::ParentDir | Component::CurDir)) => {
            part.as_os_str()
        }
        _ => path.as_os_str(),
    };
    // A label is one line, and a file name may hold a line break.
    name.to_string_lossy().replace(['\r', '\n'], " ").into()
}

/// The middle segments to collapse so that the row fits in `available`. The first and the last
/// segments are never part of the range, even when they alone do not fit.
pub fn hidden_segments(widths: &[Pixels], overflow: Pixels, available: Pixels) -> Range<usize> {
    let total = sum(widths);
    if widths.len() < 3 || total <= available {
        return 1..1;
    }
    let last = widths.len() - 1;
    let mut used = total + overflow;
    for end in 2..=last {
        used -= widths[end - 1];
        if used <= available {
            return 1..end;
        }
    }
    1..last
}

fn sum(widths: &[Pixels]) -> Pixels {
    widths.iter().fold(px(0.), |total, width| total + *width)
}

struct MeasuredWidths {
    segments: Vec<Pixels>,
    overflow: Pixels,
}

pub(super) struct PathBar {
    segments: Vec<PathSegment>,
    // Measured on the first paint after the segments change.
    widths: Option<MeasuredWidths>,
}

impl PathBar {
    pub(super) fn new(segments: Vec<PathSegment>) -> Self {
        Self {
            segments,
            widths: None,
        }
    }

    fn measure(&self, text_width: impl Fn(&SharedString, FontWeight) -> Pixels) -> MeasuredWidths {
        let item_width = |label: &SharedString, weight| text_width(label, weight) + space::S4 * 2.;
        let last = self.segments.len().saturating_sub(1);
        MeasuredWidths {
            segments: self
                .segments
                .iter()
                .enumerate()
                .map(|(ix, segment)| {
                    let mut width = item_width(&segment.label, segment_weight(ix == last));
                    if ix > 0 {
                        width += SEPARATOR_SLOT;
                    }
                    if segment.is_home {
                        width += size::ICON + space::S4;
                    }
                    width
                })
                .collect(),
            overflow: item_width(&OVERFLOW_LABEL.into(), FontWeight::NORMAL) + SEPARATOR_SLOT,
        }
    }
}

fn text_width(label: &SharedString, weight: FontWeight, window: &Window) -> Pixels {
    let mut font = window.text_style().font();
    font.weight = weight;
    let run = TextRun {
        len: label.len(),
        font,
        color: Default::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .layout_line(label, BODY_SIZE, &[run], None);
    line.width.ceil()
}

fn segment_weight(is_current: bool) -> FontWeight {
    if is_current {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::NORMAL
    }
}

impl HeaderView {
    pub(super) fn render_path_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        div()
            .id("path-bar")
            .debug_selector(|| "path-bar".into())
            .w_full()
            .h(size::CONTROL)
            .px(space::S4)
            .overflow_hidden()
            .rounded(radius::CONTROL)
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border_strong)
            .text_body()
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.focus_address(window, cx)),
            )
            .child(
                // The row is built here because what collapses depends on the width the
                // layout gave to the bar.
                canvas(
                    move |bounds, window, cx| {
                        let mut row =
                            view.update(cx, |this, cx| this.render_segments(bounds, window, cx));
                        row.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
                        row
                    },
                    |_, mut row, window, cx| row.paint(window, cx),
                )
                .size_full(),
            )
            .into_any_element()
    }

    fn render_segments(
        &mut self,
        bar: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = Theme::get(cx);
        if self.path_bar.widths.is_none() {
            let widths = self
                .path_bar
                .measure(|label, weight| text_width(label, weight, window));
            self.path_bar.widths = Some(widths);
        }
        let PathBar {
            segments,
            widths: Some(widths),
        } = &self.path_bar
        else {
            return div().into_any_element();
        };
        let available = bar.size.width - FREE_AREA;
        let hidden = hidden_segments(&widths.segments, widths.overflow, available);
        let shown_width = sum(&widths.segments) - sum(&widths.segments[hidden.clone()])
            + if hidden.is_empty() {
                px(0.)
            } else {
                widths.overflow
            };
        let last_is_cut = shown_width > available;
        let last = segments.len().saturating_sub(1);

        let mut row = div().size_full().pr(FREE_AREA).flex().items_center();
        for (ix, segment) in segments.iter().enumerate() {
            if ix == hidden.start && !hidden.is_empty() {
                row = row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(separator(&theme))
                        .child(hidden_segments_button(available, bar.bottom(), &theme, cx)),
                );
            }
            if hidden.contains(&ix) {
                continue;
            }
            let is_cut = ix == last && last_is_cut;
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .map(|el| {
                        if is_cut {
                            el.flex_1().min_w_0()
                        } else {
                            el.flex_none()
                        }
                    })
                    .when(ix > 0, |el| el.child(separator(&theme)))
                    .child(segment_item(ix, segment, ix == last, is_cut, &theme, cx)),
            );
        }
        row.into_any_element()
    }
}

fn separator(theme: &Theme) -> impl IntoElement {
    div()
        .w(SEPARATOR_SLOT)
        .flex()
        .flex_none()
        .justify_center()
        .child(animated_icon_sized(
            IconName::ChevronRight,
            IconMotion::Rest,
            SEPARATOR_ICON,
            theme.text_muted,
        ))
}

fn segment_item(
    ix: usize,
    segment: &PathSegment,
    is_current: bool,
    is_cut: bool,
    theme: &Theme,
    cx: &mut Context<HeaderView>,
) -> impl IntoElement {
    let color = if is_current {
        theme.text
    } else {
        theme.text_muted
    };
    let (hover_bg, hover_text) = (theme.surface_raised, theme.text);
    div()
        .id(("path-segment", ix))
        .debug_selector(move || format!("path-segment-{ix}"))
        .flex()
        .items_center()
        .gap(space::S4)
        .px(space::S4)
        .rounded(radius::PART)
        .font_weight(segment_weight(is_current))
        .text_color(color)
        .cursor(CursorStyle::Arrow)
        .when(is_cut, |el| el.min_w_0())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(segment.is_home, |el| {
            el.child(animated_icon_sized(
                IconName::Home,
                IconMotion::Rest,
                size::ICON,
                color,
            ))
        })
        .child(
            div()
                .map(|el| {
                    if is_cut {
                        el.ellipsize()
                    } else {
                        el.whitespace_nowrap()
                    }
                })
                .child(segment.label.clone()),
        )
        .when_some(segment.target.clone(), |el, target| {
            el.cursor(CursorStyle::PointingHand)
                .hover(move |style| style.bg(hover_bg).text_color(hover_text))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.app_state.update(cx, |state, cx| {
                        state.navigate_to(target.clone());
                        cx.notify();
                    });
                }))
        })
}

fn hidden_segments_button(
    available: Pixels,
    bar_bottom: Pixels,
    theme: &Theme,
    cx: &mut Context<HeaderView>,
) -> impl IntoElement {
    let (hover_bg, hover_text) = (theme.surface_raised, theme.text);
    div()
        .id("path-segment-more")
        .debug_selector(|| "path-segment-more".into())
        .px(space::S4)
        .rounded(radius::PART)
        .text_color(theme.text_muted)
        .cursor(CursorStyle::PointingHand)
        .hover(move |style| style.bg(hover_bg).text_color(hover_text))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
            let Some(widths) = &this.path_bar.widths else {
                return;
            };
            let hidden = hidden_segments(&widths.segments, widths.overflow, available);
            cx.emit(HeaderViewEvent::ListHiddenSegments {
                segments: this.path_bar.segments[hidden].to_vec(),
                position: point(event.position().x, bar_bottom + space::S4),
            });
        }))
        .child(OVERFLOW_LABEL)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The test platform of GPUI gives every weight the same width, so a window test cannot
    // tell which one was measured.
    #[test]
    fn the_current_folder_is_measured_in_the_weight_it_is_painted_with() {
        let segment = |label: &str| PathSegment {
            label: SharedString::from(label.to_owned()),
            target: None,
            is_home: false,
        };
        let widths = PathBar::new(vec![segment("a"), segment("b"), segment("c")])
            .measure(|_, weight| px(weight.0));

        let (normal, semibold) = (FontWeight::NORMAL.0, FontWeight::SEMIBOLD.0);
        assert_eq!(
            widths.segments[2] - widths.segments[1],
            px(semibold - normal)
        );
    }
}
