//! Contrast rules from DESIGN.md ("Colour"). A palette change that breaks
//! legibility in either theme must fail here, not in a screenshot review.

use gpui::{point, px, rgb, transparent_black, Rgba, TestAppContext, WindowAppearance};
use kwati_core::{default_icon_color, ThemePreference, ICON_TYPE_SPECS};
use kwati_gui::components::interactive::hover_bg;
use kwati_gui::theme::{theme_contrast_warnings, Theme, ThemePalettes};
use kwati_gui::tokens::size;
use kwati_gui::views::sidebar_view::{usage_bar_color, usage_track_color};

fn luminance(c: Rgba) -> f32 {
    let channel = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn themes() -> [(&'static str, Theme); 2] {
    [("light", Theme::light()), ("dark", Theme::dark())]
}

#[test]
fn text_and_state_colours_reach_4_5_on_every_surface() {
    for (name, t) in themes() {
        let foregrounds = [
            ("text", t.text),
            ("text_muted", t.text_muted),
            ("accent", t.accent),
            ("secondary", t.secondary),
            ("danger", t.danger),
            ("warning", t.warning),
        ];
        let surfaces = [
            ("bg", t.bg),
            ("surface", t.surface),
            ("surface_raised", t.surface_raised),
        ];
        for (fg_name, fg) in foregrounds {
            for (bg_name, bg) in surfaces {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{name}: {fg_name} on {bg_name} is {ratio:.2}:1"
                );
            }
        }
    }
}

// A drive's free space is muted and a reconnecting server is a warning, and both are small text
// on sidebar rows, which sit on the frame.
#[test]
fn small_text_stays_legible_on_a_hovered_row() {
    for (name, t) in themes() {
        for under in [t.bg, t.surface] {
            let row = under.blend(hover_bg(transparent_black(), 1., &t).into());
            for (fg_name, fg) in [("text_muted", t.text_muted), ("warning", t.warning)] {
                let ratio = contrast(fg, row);
                assert!(
                    ratio >= 4.5,
                    "{name}: {fg_name} on a hovered row is {ratio:.2}:1"
                );
            }
        }
    }
}

#[test]
fn the_usage_bar_of_a_drive_stands_out_on_every_row() {
    for (name, t) in themes() {
        let normal = contrast(usage_track_color(false, 0., &t).into(), t.bg);
        assert_eq!(usage_track_color(false, 0., &t), t.border.into());
        for (row, bg, is_active, hover) in [
            ("hovered", t.surface_raised, false, 1.),
            ("active", t.selection, true, 0.),
        ] {
            let track = usage_track_color(is_active, hover, &t).into();
            let ratio = contrast(track, bg);
            assert!(
                ratio >= normal,
                "{name}: track on a {row} row is {ratio:.2}:1, {normal:.2}:1 on a normal one"
            );
            for used in [0.5, 0.95] {
                let ratio = contrast(usage_bar_color(used, is_active, &t), track);
                assert!(
                    ratio >= 3.,
                    "{name}: fill at {used} on a {row} row is {ratio:.2}:1"
                );
            }
        }
    }
}

#[test]
fn text_stays_legible_on_selection_and_accent_fills() {
    for (name, t) in themes() {
        let ratio = contrast(t.text, t.selection);
        assert!(ratio >= 4.5, "{name}: text on selection is {ratio:.2}:1");
        let ratio = contrast(t.on_accent, t.accent);
        assert!(ratio >= 4.5, "{name}: on_accent on accent is {ratio:.2}:1");
    }
}

#[test]
fn menus_and_the_view_switcher_stay_legible() {
    for (name, t) in themes() {
        // text_muted is left out of menu_hover: it is 4.44:1 there in the dark theme, so a
        // highlighted row shows its shortcut in text.
        for (pair, fg, bg) in [
            ("text on menu", t.text, t.menu),
            ("text_muted on menu", t.text_muted, t.menu),
            ("danger on menu", t.danger, t.menu),
            ("text on menu_hover", t.text, t.menu_hover),
            ("danger on menu_hover", t.danger, t.menu_hover),
            ("text on segment", t.text, t.segment),
        ] {
            let ratio = contrast(fg, bg);
            assert!(ratio >= 4.5, "{name}: {pair} is {ratio:.2}:1");
        }
        assert_ne!(
            t.segment, t.surface_raised,
            "{name}: the active segment is invisible on its track"
        );
    }
}

#[test]
fn menu_and_segment_colours_match_the_design_document() {
    let design = include_str!("../../../DESIGN.md");
    for (token, light, dark) in [
        ("menu", Theme::light().menu, Theme::dark().menu),
        (
            "menu-hover",
            Theme::light().menu_hover,
            Theme::dark().menu_hover,
        ),
        ("segment", Theme::light().segment, Theme::dark().segment),
    ] {
        let row = design
            .lines()
            .find(|line| line.starts_with(&format!("| `{token}` |")))
            .unwrap_or_else(|| panic!("DESIGN.md has no row for {token}"));
        let documented: Vec<Rgba> = row
            .split('`')
            .filter_map(|cell| cell.strip_prefix('#'))
            .map(|hex| rgb(u32::from_str_radix(hex, 16).unwrap()))
            .collect();
        assert_eq!(documented, [light, dark], "{token}");
    }
}

// A dark theme hides a light shadow, so each layer is stronger there.
#[test]
fn the_floating_shadow_is_wide_below_and_tight_at_the_edge() {
    for (name, theme, opacities) in [
        ("light", Theme::light(), [0.14, 0.1]),
        ("dark", Theme::dark(), [0.5, 0.3]),
    ] {
        let shadow = theme.floating_shadow();
        let alphas: Vec<f32> = shadow.iter().map(|layer| layer.color.a).collect();
        assert_eq!(alphas, opacities, "{name}");
        let shape: Vec<_> = shadow
            .iter()
            .map(|layer| (layer.offset, layer.blur_radius, layer.spread_radius))
            .collect();
        assert_eq!(
            shape,
            [
                (point(px(0.), px(12.)), px(14.), px(0.)),
                (point(px(0.), px(1.)), px(3.), px(0.)),
            ],
            "{name}"
        );
        assert!(shadow.iter().all(|layer| layer.color.l == 0.), "{name}");
    }
}

#[test]
fn border_strong_reaches_3_on_every_surface() {
    for (name, t) in themes() {
        for (bg_name, bg) in [
            ("bg", t.bg),
            ("surface", t.surface),
            ("surface_raised", t.surface_raised),
        ] {
            let ratio = contrast(t.border_strong, bg);
            assert!(
                ratio >= 3.0,
                "{name}: border_strong on {bg_name} is {ratio:.2}:1"
            );
        }
    }
}

#[test]
fn each_system_appearance_maps_to_its_theme() {
    assert_eq!(
        Theme::for_appearance(WindowAppearance::Light),
        Theme::light()
    );
    assert_eq!(
        Theme::for_appearance(WindowAppearance::VibrantLight),
        Theme::light()
    );
    assert_eq!(Theme::for_appearance(WindowAppearance::Dark), Theme::dark());
    assert_eq!(
        Theme::for_appearance(WindowAppearance::VibrantDark),
        Theme::dark()
    );
}

#[test]
fn the_sheet_shadow_and_frame_sizes_match_the_design() {
    for (name, theme, opacity) in [
        ("light", Theme::light(), 0.07),
        ("dark", Theme::dark(), 0.2),
    ] {
        let shadow = theme.sheet_shadow();
        assert_eq!(shadow.len(), 1, "{name}");
        assert_eq!(shadow[0].color.a, opacity, "{name}");
        assert_eq!(shadow[0].offset, point(px(0.), px(2.)), "{name}");
        assert_eq!(shadow[0].blur_radius, px(4.), "{name}");
        assert_eq!(shadow[0].spread_radius, px(0.), "{name}");
    }
    assert_eq!(size::TOOLBAR, px(48.));
    assert_eq!(size::SIDEBAR_ROW, px(28.));
    assert_eq!(size::STATUS_BAR, px(28.));
    assert_eq!(size::CONTROL, px(28.));
    assert_eq!(size::ROW_INSET, px(6.));
}

#[test]
fn a_chosen_theme_ignores_the_system_appearance() {
    for appearance in [
        WindowAppearance::Light,
        WindowAppearance::VibrantLight,
        WindowAppearance::Dark,
        WindowAppearance::VibrantDark,
    ] {
        assert_eq!(
            Theme::resolve(ThemePreference::Light, &Default::default(), appearance),
            Theme::light()
        );
        assert_eq!(
            Theme::resolve(ThemePreference::Dark, &Default::default(), appearance),
            Theme::dark()
        );
        assert_eq!(
            Theme::resolve(ThemePreference::System, &Default::default(), appearance),
            Theme::for_appearance(appearance)
        );
    }
}

// The test platform reports a light system, while the fallback theme is dark: views must
// pick up the system theme, not the fallback.
#[gpui::test]
fn views_read_the_theme_of_the_system(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert_eq!(Theme::get(cx), Theme::default());
        Theme::apply(
            ThemePreference::System,
            &Default::default(),
            cx.window_appearance(),
            cx,
        );
        assert_eq!(Theme::get(cx), Theme::light());
    });
}

#[test]
fn default_icon_colours_reach_4_5_on_every_surface() {
    for (theme_name, t) in themes() {
        let surfaces = [
            ("bg", t.bg),
            ("surface", t.surface),
            ("surface_raised", t.surface_raised),
        ];
        for spec in ICON_TYPE_SPECS {
            let fg = t.resolve_icon_color(default_icon_color(spec.key));
            for (bg_name, bg) in surfaces {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{theme_name}: icon '{}' on {bg_name} is {ratio:.2}:1",
                    spec.key
                );
            }
        }
    }
}

#[test]
fn frame_overlay_min_opacity_preserves_contrast_for_white_black_and_saturated_images() {
    let white = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 255, 255, 255]));
    let black = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 0, 255]));
    let saturated_red = image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255]));
    let saturated_green = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 255, 0, 255]));
    let saturated_blue = image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 255, 255]));

    // A mixed image whose darkest pixel by luminance is gray (0.295) while also containing
    // saturated blue (slightly higher luminance, but requires higher overlay opacity in light theme).
    let mut mixed = image::RgbaImage::from_pixel(16, 16, image::Rgba([75, 75, 75, 255]));
    for y in 0..8 {
        for x in 0..16 {
            mixed.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
        }
    }

    for (theme_name, t) in themes() {
        for (img_name, img) in [
            ("white", &white),
            ("black", &black),
            ("saturated_red", &saturated_red),
            ("saturated_green", &saturated_green),
            ("saturated_blue", &saturated_blue),
            ("mixed_gray_and_blue", &mixed),
        ] {
            let min_alpha = t.min_frame_overlay_opacity_for_image(img);
            assert!(
                (0.0..=1.0).contains(&min_alpha),
                "{theme_name} {img_name}: invalid min_alpha {min_alpha}"
            );

            for px in img.pixels() {
                let under = Rgba {
                    r: f32::from(px.0[0]) / 255.0,
                    g: f32::from(px.0[1]) / 255.0,
                    b: f32::from(px.0[2]) / 255.0,
                    a: f32::from(px.0[3]) / 255.0,
                };
                let blended = under.blend(Rgba {
                    a: min_alpha,
                    ..t.bg
                });
                for (fg_name, fg) in [
                    ("text", t.text),
                    ("text_muted", t.text_muted),
                    ("secondary", t.secondary),
                    ("danger", t.danger),
                    ("warning", t.warning),
                ] {
                    let ratio = contrast(fg, blended);
                    assert!(
                        ratio >= 4.5,
                        "{theme_name} {img_name}: {fg_name} fell to {ratio:.3}:1 at alpha={min_alpha:.4}"
                    );
                }
                let accent_ratio = contrast(t.accent, blended);
                assert!(
                    accent_ratio >= 3.0,
                    "{theme_name} {img_name}: accent fell to {accent_ratio:.3}:1 at alpha={min_alpha:.4}"
                );
            }

            if min_alpha > 0.02 {
                let too_low = (min_alpha - 0.02).max(0.0);
                let any_failed = img.pixels().any(|px| {
                    let under = Rgba {
                        r: f32::from(px.0[0]) / 255.0,
                        g: f32::from(px.0[1]) / 255.0,
                        b: f32::from(px.0[2]) / 255.0,
                        a: f32::from(px.0[3]) / 255.0,
                    };
                    let blended = under.blend(Rgba { a: too_low, ..t.bg });
                    !t.frame_contrast_passes(blended)
                });
                assert!(
                    any_failed,
                    "{theme_name} {img_name}: lowering below {min_alpha:.4} should break contrast"
                );
            }
        }
    }

    // Pure black in light theme requires ~94% overlay opacity; pure white in dark theme ~88%.
    assert!(
        Theme::light().min_frame_overlay_opacity_for_image(&black) >= 0.93,
        "black in light theme needs ~94%+ overlay"
    );
    assert!(
        Theme::dark().min_frame_overlay_opacity_for_image(&white) >= 0.87,
        "white in dark theme needs ~87%+ overlay"
    );
    // Pure white in light theme and pure black in dark theme need 0% extra overlay.
    assert_eq!(
        Theme::light().min_frame_overlay_opacity_for_image(&white),
        0.0
    );
    assert_eq!(
        Theme::dark().min_frame_overlay_opacity_for_image(&black),
        0.0
    );
}

fn theme_file(content: &str) -> (std::path::PathBuf, kwati_core::ThemeFile) {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "kwati_gui_theme_file_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t.toml"), content).unwrap();
    let file = kwati_core::load_theme(&dir, "t").file.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (dir, file)
}

#[test]
fn every_token_of_a_theme_file_replaces_its_own_colour_only() {
    let base = Theme::dark();
    for (ix, token) in kwati_core::THEME_TOKENS.iter().enumerate() {
        let (_, file) = theme_file(&format!("[dark]\n{token} = \"#123456\"\n"));
        let theme = ThemePalettes::from_file(&file).dark;
        let fields = |t: Theme| {
            [
                t.bg,
                t.surface,
                t.surface_raised,
                t.menu,
                t.menu_hover,
                t.segment,
                t.border,
                t.border_strong,
                t.text,
                t.text_muted,
                t.accent,
                t.on_accent,
                t.selection,
                t.secondary,
                t.danger,
                t.warning,
            ]
        };
        let mut expected = fields(base);
        expected[ix] = rgb(0x123456);
        assert_eq!(fields(theme), expected, "{token}");
        assert_eq!(theme.scrim, base.scrim);
    }
}

#[test]
fn a_two_mode_theme_follows_the_appearance_and_a_one_mode_theme_does_not() {
    let built_in = ThemePalettes::default();
    assert_eq!(built_in.light, Theme::light());
    assert_eq!(built_in.dark, Theme::dark());
    assert!(!built_in.one_mode);

    let resolve = |palettes: &ThemePalettes, mode, appearance| {
        Theme::resolve(mode, palettes, appearance).bg
    };
    let (_, both) = theme_file("[light]\nbg = \"#FFFFFF\"\n[dark]\nbg = \"#000000\"\n");
    let both = ThemePalettes::from_file(&both);
    assert!(!both.one_mode);
    let system = ThemePreference::System;
    assert_eq!(
        resolve(&both, system, WindowAppearance::Light),
        rgb(0xFFFFFF)
    );
    assert_eq!(
        resolve(&both, system, WindowAppearance::Dark),
        rgb(0x000000)
    );

    let (_, one) = theme_file("[dark]\nbg = \"#000000\"\n");
    let one = ThemePalettes::from_file(&one);
    assert!(one.one_mode);
    for mode in [system, ThemePreference::Light, ThemePreference::Dark] {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            assert_eq!(resolve(&one, mode, appearance), rgb(0x000000));
        }
    }
}

#[test]
fn the_contrast_check_names_the_failing_token_and_surface() {
    assert!(Theme::light().low_contrast().is_empty());
    assert!(Theme::dark().low_contrast().is_empty());

    let (_, file) = theme_file("[dark]\ntext-muted = \"#231D19\"\n");
    let warnings = theme_contrast_warnings(&file);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("`text-muted`"));
    assert!(warnings[0].contains("surface-raised"));
}

#[test]
fn the_overlay_floor_is_that_of_the_custom_palette() {
    let white = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 255, 255, 255]));
    let (_, file) = theme_file("[dark]\nbg = \"#000000\"\ntext-muted = \"#FFFFFF\"\n");
    let custom = ThemePalettes::from_file(&file).dark;
    let floor = custom.min_frame_overlay_opacity_for_image(&white);
    assert!(floor > 0.0 && floor < 1.0, "{floor}");
    assert_ne!(
        floor,
        Theme::dark().min_frame_overlay_opacity_for_image(&white)
    );
}
