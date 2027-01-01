use kwati_gui::components::ScrollbarState;

#[test]
fn scrollbar_state_metrics() {
    let mut state = ScrollbarState::new(100, 20);
    assert!(state.can_scroll());
    assert_eq!(state.scroll_ratio(), 0.0);
    assert!((state.thumb_ratio() - 0.2).abs() < 0.001);

    state.set_metrics(100, 20, 40);
    assert_eq!(state.current_offset, 40);
    assert!((state.scroll_ratio() - 0.5).abs() < 0.001);

    // Bounded at max offset (100 - 20 = 80)
    state.set_metrics(100, 20, 200);
    assert_eq!(state.current_offset, 80);
    assert_eq!(state.scroll_ratio(), 1.0);

    // Non-scrollable when total <= visible
    state.set_metrics(10, 20, 0);
    assert!(!state.can_scroll());
    assert_eq!(state.scroll_ratio(), 0.0);
}

#[gpui::test]
fn a_password_field_hides_its_text_from_the_clipboard(cx: &mut gpui::TestAppContext) {
    use gpui::ClipboardItem;
    use kwati_gui::components::{register_text_input_keybindings, TextInput};

    cx.update(register_text_input_keybindings);
    let (input, cx) = cx.add_window_view(|_, cx| {
        let mut input = TextInput::password("Password", cx);
        input.set_text("s3cret", cx);
        input
    });
    input.update_in(cx, |input, window, cx| {
        input.focus_handle.focus(window);
        assert!(input.masked);
        let _ = cx;
    });
    cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
    cx.simulate_keystrokes("ctrl-a ctrl-c ctrl-x");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("before".into()),
        "neither copy nor cut reaches the clipboard"
    );
    input.read_with(cx, |input, _| assert_eq!(input.text(), "s3cret"));
}

#[gpui::test]
fn text_input_word_navigation_and_deletion(cx: &mut gpui::TestAppContext) {
    use kwati_gui::components::{register_text_input_keybindings, TextInput};

    cx.update(register_text_input_keybindings);
    let (input, cx) = cx.add_window_view(|_, cx| {
        let mut input = TextInput::new(cx);
        input.set_text("alpha beta gamma", cx);
        input
    });
    input.update_in(cx, |input, window, cx| {
        input.focus_handle.focus(window);
        let _ = cx;
    });
    // Cursor starts at end ("alpha beta gamma|").
    // Ctrl+Backspace removes "gamma" -> "alpha beta ".
    cx.simulate_keystrokes("ctrl-backspace");
    input.read_with(cx, |input, _| assert_eq!(input.text(), "alpha beta "));

    // Ctrl+Left moves to start of "beta", then Ctrl+Delete removes "beta" -> "alpha  ".
    cx.simulate_keystrokes("ctrl-left ctrl-delete");
    input.read_with(cx, |input, _| assert_eq!(input.text(), "alpha  "));

    // Ctrl+Left moves to start of "alpha", Ctrl+Shift+Right selects "alpha", Backspace leaves "  ".
    cx.simulate_keystrokes("ctrl-left ctrl-shift-right backspace");
    input.read_with(cx, |input, _| assert_eq!(input.text(), "  "));
}

#[test]
fn the_shape_scale_matches_the_design_document() {
    use gpui::px;
    use kwati_gui::tokens::radius;

    assert_eq!(
        [radius::PART, radius::CONTROL, radius::PANEL],
        [px(4.), px(8.), px(12.)]
    );
}

#[test]
fn a_dialog_card_has_the_panel_radius_and_the_floating_shadow() {
    use gpui::{px, Styled};
    use kwati_gui::components::interactive::modal_card_shell;
    use kwati_gui::theme::Theme;
    use kwati_gui::tokens::radius;

    for theme in [Theme::light(), Theme::dark()] {
        let mut card = modal_card_shell("card", px(420.), theme.border, &theme);
        let style = card.style();
        assert_eq!(style.corner_radii.top_left, Some(radius::PANEL.into()));
        assert_eq!(style.corner_radii.bottom_right, Some(radius::PANEL.into()));
        assert_eq!(style.box_shadow, Some(theme.floating_shadow()));
    }
}

#[gpui::test]
fn a_tooltip_is_drawn_as_a_small_menu(cx: &mut gpui::TestAppContext) {
    use gpui::{
        div, Animation, AnimationElement, AnimationExt, Div, InteractiveElement, IntoElement,
        Render, Stateful, Styled, WindowAppearance,
    };
    use kwati_core::ThemePreference;
    use kwati_gui::components::Tooltip;
    use kwati_gui::theme::Theme;
    use kwati_gui::tokens::radius;
    use std::time::Duration;

    let cx = cx.add_empty_window();
    for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
        cx.update(|window, cx| {
            Theme::apply(ThemePreference::System, appearance, cx);
            let theme = Theme::get(cx);
            let tooltip = Tooltip::text("Copiar")(window, cx)
                .downcast::<Tooltip>()
                .unwrap();
            tooltip.update(cx, |tooltip, cx| {
                let mut element = tooltip.render(window, cx).into_any_element();
                let animated = element
                    .downcast_mut::<AnimationElement<Stateful<Div>>>()
                    .unwrap();
                let blank = div().id("blank").with_animation(
                    "blank",
                    Animation::new(Duration::ZERO),
                    |element, _| element,
                );
                std::mem::replace(animated, blank).map_element(|mut chrome| {
                    let style = chrome.style();
                    assert_eq!(style.background, Some(theme.menu.into()));
                    assert_eq!(style.corner_radii.top_left, Some(radius::CONTROL.into()));
                    assert_eq!(style.box_shadow, Some(theme.floating_shadow()));
                    chrome
                });
            });
        });
    }
}

/// Text can change another pane and leave the field as it was, so the field is reused while its
/// input handler is out of the window. Losing its place there would leave it without keyboard.
#[gpui::test]
fn a_reused_field_keeps_taking_text_when_the_window_is_drawn_while_it_arrives(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{
        canvas, div, prelude::*, AnyView, App, Bounds, Context, Entity, FocusHandle, InputHandler,
        Pixels, Point, Render, StyleRefinement, UTF16Selection, Window,
    };
    use std::ops::Range;

    struct Typed(String);

    impl Render for Typed {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child(self.0.clone())
        }
    }

    struct Field {
        typed: Entity<Typed>,
        focus_handle: FocusHandle,
    }

    impl Render for Field {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let typed = self.typed.clone();
            let focus_handle = self.focus_handle.clone();
            div().track_focus(&self.focus_handle).child(canvas(
                |_, _, _| (),
                move |_, _, window, cx| window.handle_input(&focus_handle, TypeInto(typed), cx),
            ))
        }
    }

    struct TypeInto(Entity<Typed>);

    impl InputHandler for TypeInto {
        fn replace_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            text: &str,
            _: &mut Window,
            cx: &mut App,
        ) {
            self.0.update(cx, |typed, cx| {
                typed.0.push_str(text);
                cx.notify();
            });
        }

        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Option<UTF16Selection> {
            None
        }

        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            None
        }

        fn text_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            None
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}

        fn bounds_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Bounds<Pixels>> {
            None
        }

        fn character_index_for_point(
            &mut self,
            _: Point<Pixels>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<usize> {
            None
        }
    }

    struct Panes {
        field: Entity<Field>,
        typed: Entity<Typed>,
    }

    impl Render for Panes {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(AnyView::from(self.field.clone()).cached(StyleRefinement::default()))
                .child(AnyView::from(self.typed.clone()).cached(StyleRefinement::default()))
        }
    }

    let (panes, cx) = cx.add_window_view(|window, cx| {
        let typed = cx.new(|_| Typed(String::new()));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let field = cx.new(|_| Field {
            typed: typed.clone(),
            focus_handle,
        });
        Panes { field, typed }
    });
    cx.run_until_parked();

    let typed = panes.read_with(cx, |panes, _| panes.typed.clone());
    for text in ["a", "b", "c"] {
        cx.simulate_ime_commit(text);
        typed.update(cx, |_, cx| cx.notify());
    }

    typed.read_with(cx, |typed, _| assert_eq!(typed.0, "abc"));
}
