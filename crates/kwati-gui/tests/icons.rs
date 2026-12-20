use gpui::{point, px, AssetSource};
use kwati_gui::components::icon::{
    file_dog_ear_triangle, folder_flap_geometry, icon_unit_scale, proportional_icon_offset,
};
use kwati_gui::components::{Assets, IconName, IconPart};

// gpui looks icons up by path at paint time; a path the asset source does not serve
// renders nothing, silently.
#[test]
fn every_icon_is_served_at_its_path() {
    for name in IconName::ALL {
        let bytes = Assets
            .load(name.path())
            .unwrap()
            .unwrap_or_else(|| panic!("{name:?} is not served at {}", name.path()));
        assert!(bytes.starts_with(b"<svg"), "{name:?} is not an SVG");
    }
}

#[test]
fn every_animated_icon_part_is_served_at_its_path() {
    for part in IconPart::ALL {
        let bytes = Assets
            .load(part.path())
            .unwrap()
            .unwrap_or_else(|| panic!("{part:?} is not served at {}", part.path()));
        assert!(bytes.starts_with(b"<svg"), "{part:?} is not an SVG");
    }
}

#[test]
fn unknown_paths_load_nothing() {
    assert!(Assets.load("icons/missing.svg").unwrap().is_none());
    assert!(Assets
        .load("stroke:bad:icons/folder.svg")
        .unwrap()
        .is_none());
    assert!(Assets
        .load("stroke:9.0:icons/folder.svg")
        .unwrap()
        .is_none());
}

#[test]
fn every_builtin_svg_uses_refined_stroke_and_scales_via_stroke_prefix() {
    for name in IconName::ALL {
        let bytes = Assets.load(name.path()).unwrap().unwrap();
        let svg = std::str::from_utf8(&bytes).unwrap();
        assert!(
            svg.contains("stroke-width=\"1.15\""),
            "{name:?} should use 1.15 stroke-width"
        );
    }

    let scaled_bytes = Assets
        .load("stroke:0.76:icons/folder.svg")
        .unwrap()
        .unwrap();
    let scaled_svg = std::str::from_utf8(&scaled_bytes).unwrap();
    assert!(scaled_svg.contains("stroke-width=\"0.76\""));
    assert!(!scaled_svg.contains("stroke-width=\"1.15\""));
}

#[test]
fn proportional_icon_offset_scales_linearly_with_icon_size() {
    assert!((icon_unit_scale(px(16.0)) - 1.0).abs() < 1e-6);
    assert!((icon_unit_scale(px(64.0)) - 4.0).abs() < 1e-6);

    assert_eq!(
        proportional_icon_offset(px(16.0), -3.0, 0.0),
        point(px(-3.0), px(0.0))
    );
    assert_eq!(
        proportional_icon_offset(px(64.0), -3.0, 0.0),
        point(px(-12.0), px(0.0))
    );
    assert_eq!(
        proportional_icon_offset(px(16.0), 0.0, -1.75),
        point(px(0.0), px(-1.75))
    );
    assert_eq!(
        proportional_icon_offset(px(64.0), 0.0, -1.75),
        point(px(0.0), px(-7.0))
    );
    assert_eq!(
        proportional_icon_offset(px(64.0), 0.0, -2.4),
        point(px(0.0), px(-9.6))
    );
}

#[test]
fn dog_ear_fold_keeps_hinge_pinned_and_interpolates_tip() {
    for f in [0.0_f32, 0.25, 0.5, 0.75, 1.0, -0.2, 1.4] {
        let (h0, tip, h1) = file_dog_ear_triangle(f);
        assert_eq!(h0, (8.75, 1.75));
        assert_eq!(h1, (11.75, 4.75));
        assert!((8.75..=11.65 + 1e-5).contains(&tip.0));
        assert!((1.85 - 1e-5..=4.75 + 1e-5).contains(&tip.1));
    }

    let (_, tip_rest, _) = file_dog_ear_triangle(0.0);
    assert!((tip_rest.0 - 8.75).abs() < 1e-5 && (tip_rest.1 - 4.75).abs() < 1e-5);

    let (_, tip_mid, _) = file_dog_ear_triangle(0.5);
    assert!((tip_mid.0 - 10.2).abs() < 1e-5 && (tip_mid.1 - 3.3).abs() < 1e-5);

    let (_, tip_open, _) = file_dog_ear_triangle(1.0);
    assert!((tip_open.0 - 11.65).abs() < 1e-5 && (tip_open.1 - 1.85).abs() < 1e-5);
}

#[test]
fn folder_flap_keeps_bottom_edge_anchored_and_mark_inside_flap() {
    for f in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
        let g = folder_flap_geometry(f);
        assert_eq!(g.bottom_y, 13.25);
        assert!(g.top_left_x >= 0.0 && g.top_right_x <= 16.0);
        assert!(g.top_y >= 6.5 && g.top_y < g.bottom_y);

        // Reproduce GPUI's center-origin (y = 8.0) scale + translation for folder marks.
        let map_y = |y: f32| 8.0 + (y - 8.0) * g.mark_scale_y + g.mark_translate_y;
        assert!(
            (map_y(13.25) - 13.25).abs() < 1e-5,
            "bottom anchor drifted at f={f}"
        );
        assert!(
            map_y(6.75) > g.top_y,
            "highest folder mark top escaped above flap top at f={f}"
        );
        assert!(
            map_y(11.25) < g.bottom_y,
            "lowest folder mark bottom escaped below flap bottom at f={f}"
        );
    }
}
