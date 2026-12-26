use gpui::{black, point, px, rgb, rgba, App, BoxShadow, Global, Rgba, WindowAppearance};
use kwati_core::{IconColor, ThemeColors, ThemeFile, ThemePreference, THEME_TOKENS};

/// Colour tokens from the Kwatí design standard (`DESIGN.md`, "Colour").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    pub bg: Rgba,
    pub surface: Rgba,
    pub surface_raised: Rgba,
    pub menu: Rgba,
    pub menu_hover: Rgba,
    pub segment: Rgba,
    pub border: Rgba,
    pub border_strong: Rgba,
    pub text: Rgba,
    pub text_muted: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub selection: Rgba,
    pub secondary: Rgba,
    pub danger: Rgba,
    pub warning: Rgba,
    /// Dims the window behind a dialog. Not a palette colour: it is `text` (light)
    /// or black (dark) at partial opacity, so the window stays recognisable.
    pub scrim: Rgba,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Global for Theme {}

/// The two palettes of the active colour theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemePalettes {
    pub light: Theme,
    pub dark: Theme,
    /// The theme has one mode only, so both palettes are that one.
    pub one_mode: bool,
}

impl Default for ThemePalettes {
    /// The built-in theme.
    fn default() -> Self {
        Self {
            light: Theme::light(),
            dark: Theme::dark(),
            one_mode: false,
        }
    }
}

impl ThemePalettes {
    /// Each table replaces tokens of the built-in palette of its own mode.
    pub fn from_file(file: &ThemeFile) -> Self {
        let light = file.light.map(|c| Theme::light().with_colors(&c));
        let dark = file.dark.map(|c| Theme::dark().with_colors(&c));
        match (light, dark) {
            (Some(light), Some(dark)) => Self {
                light,
                dark,
                one_mode: false,
            },
            (Some(only), None) | (None, Some(only)) => Self {
                light: only,
                dark: only,
                one_mode: true,
            },
            (None, None) => Self::default(),
        }
    }
}

/// Where the tables of `file` fall below the 4.5:1 of `DESIGN.md`, one line per token.
pub fn theme_contrast_warnings(file: &ThemeFile) -> Vec<String> {
    let tables = [
        ("claro", file.light.map(|c| Theme::light().with_colors(&c))),
        ("escuro", file.dark.map(|c| Theme::dark().with_colors(&c))),
    ];
    let mut warnings = Vec::new();
    for (mode, theme) in tables {
        let Some(theme) = theme else {
            continue;
        };
        for (token, surfaces) in theme.low_contrast() {
            warnings.push(format!(
                "Modo {mode}: `{token}` abaixo de 4,5:1 em {}.",
                surfaces.join(", ")
            ));
        }
    }
    warnings
}

impl Theme {
    /// `self` with the tokens that `colors` sets; `scrim` is not one of them.
    pub fn with_colors(mut self, colors: &ThemeColors) -> Self {
        // In the order of `THEME_TOKENS`.
        let fields: [&mut Rgba; THEME_TOKENS.len()] = [
            &mut self.bg,
            &mut self.surface,
            &mut self.surface_raised,
            &mut self.menu,
            &mut self.menu_hover,
            &mut self.segment,
            &mut self.border,
            &mut self.border_strong,
            &mut self.text,
            &mut self.text_muted,
            &mut self.accent,
            &mut self.on_accent,
            &mut self.selection,
            &mut self.secondary,
            &mut self.danger,
            &mut self.warning,
        ];
        for (field, color) in fields.into_iter().zip(colors) {
            if let Some(color) = color {
                *field = rgb(*color);
            }
        }
        self
    }

    /// The foreground tokens below 4.5:1, each with the surfaces it fails on.
    pub fn low_contrast(&self) -> Vec<(&'static str, Vec<&'static str>)> {
        let surfaces = [
            ("bg", self.bg),
            ("surface", self.surface),
            ("surface-raised", self.surface_raised),
        ];
        let menu = ("menu", self.menu);
        let menu_hover = ("menu-hover", self.menu_hover);
        let on = |extra: &[(&'static str, Rgba)]| [&surfaces[..], extra].concat();
        let pairs = [
            (
                "text",
                self.text,
                on(&[
                    ("selection", self.selection),
                    menu,
                    menu_hover,
                    ("segment", self.segment),
                ]),
            ),
            ("text-muted", self.text_muted, on(&[menu])),
            ("accent", self.accent, on(&[])),
            ("secondary", self.secondary, on(&[])),
            ("danger", self.danger, on(&[menu, menu_hover])),
            ("warning", self.warning, on(&[])),
            ("on-accent", self.on_accent, vec![("accent", self.accent)]),
        ];
        pairs
            .into_iter()
            .filter_map(|(token, color, surfaces)| {
                let failing: Vec<_> = surfaces
                    .into_iter()
                    .filter(|(_, surface)| contrast_ratio(color, *surface) < 4.5)
                    .map(|(name, _)| name)
                    .collect();
                (!failing.is_empty()).then_some((token, failing))
            })
            .collect()
    }

    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
        }
    }

    /// The palette for the user's choice, which only `System` leaves to the system's `appearance`.
    pub fn resolve(
        preference: ThemePreference,
        palettes: &ThemePalettes,
        appearance: WindowAppearance,
    ) -> Self {
        if Self::wants_dark(preference, appearance) {
            palettes.dark
        } else {
            palettes.light
        }
    }

    /// Whether the mode in use is the dark one.
    pub fn wants_dark(preference: ThemePreference, appearance: WindowAppearance) -> bool {
        match preference {
            ThemePreference::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            ThemePreference::Light => false,
            ThemePreference::Dark => true,
        }
    }

    /// The active theme. Views built without a running app (as in tests) get the default.
    pub fn get(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// Switches every window to the theme [`Self::resolve`] picks.
    pub fn apply(
        preference: ThemePreference,
        palettes: &ThemePalettes,
        appearance: WindowAppearance,
        cx: &mut App,
    ) {
        let theme = Self::resolve(preference, palettes, appearance);
        if cx.try_global::<Self>() != Some(&theme) {
            cx.set_global(theme);
            cx.refresh_windows();
        }
    }

    pub fn light() -> Self {
        Self {
            bg: rgb(0xF4EEE4),
            surface: rgb(0xFBF7F0),
            surface_raised: rgb(0xECE3D5),
            menu: rgb(0xFBF7F0),
            menu_hover: rgb(0xECE3D5),
            segment: rgb(0xFBF7F0),
            border: rgb(0xD9CCB8),
            border_strong: rgb(0x8C7B69),
            text: rgb(0x2B211A),
            text_muted: rgb(0x6B5B4D),
            accent: rgb(0xA8481F),
            on_accent: rgb(0xFFF8F0),
            selection: rgb(0xEBCDB6),
            secondary: rgb(0x3F6B4A),
            danger: rgb(0xB3261E),
            warning: rgb(0x8A5A00),
            scrim: rgba(0x2B211A66),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg: rgb(0x1C1714),
            surface: rgb(0x231D19),
            surface_raised: rgb(0x2C2420),
            menu: rgb(0x2C2420),
            menu_hover: rgb(0x3D332C),
            segment: rgb(0x3D332C),
            border: rgb(0x3D332C),
            border_strong: rgb(0x8A7A6B),
            text: rgb(0xEDE4D8),
            text_muted: rgb(0xA8998A),
            accent: rgb(0xE0824F),
            on_accent: rgb(0x1C1714),
            selection: rgb(0x4A2E20),
            secondary: rgb(0x7FB08A),
            danger: rgb(0xF2857C),
            warning: rgb(0xE0B050),
            scrim: rgba(0x00000099),
        }
    }

    pub fn is_dark(&self) -> bool {
        (0.2126 * self.bg.r + 0.7152 * self.bg.g + 0.0722 * self.bg.b) < 0.5
    }

    /// The one shadow of every floating layer: menus, dialogs, tooltips, and drag previews.
    pub fn floating_shadow(&self) -> Vec<BoxShadow> {
        let (ambient, contact) = if self.is_dark() {
            (0.5, 0.3)
        } else {
            (0.14, 0.1)
        };
        // gpui takes the blur radius as the Gaussian's standard deviation, so 14 px here
        // spreads as far as a 28 px blur in Figma or CSS.
        vec![
            BoxShadow {
                color: black().opacity(ambient),
                offset: point(px(0.), px(12.)),
                blur_radius: px(14.),
                spread_radius: px(0.),
            },
            BoxShadow {
                color: black().opacity(contact),
                offset: point(px(0.), px(1.)),
                blur_radius: px(3.),
                spread_radius: px(0.),
            },
        ]
    }

    /// The shadow that lifts the sheet off the window frame, meant to be barely visible.
    pub fn sheet_shadow(&self) -> Vec<BoxShadow> {
        let opacity = if self.is_dark() { 0.2 } else { 0.07 };
        vec![BoxShadow {
            color: black().opacity(opacity),
            offset: point(px(0.), px(2.)),
            blur_radius: px(4.),
            spread_radius: px(0.),
        }]
    }

    /// Resolves an [`IconColor`] token or hex/adaptive color against this theme.
    pub fn resolve_icon_color(&self, color: IconColor) -> Rgba {
        match color {
            IconColor::Text => self.text,
            IconColor::Muted => self.text_muted,
            IconColor::Accent => self.accent,
            IconColor::Secondary => self.secondary,
            IconColor::Danger => self.danger,
            IconColor::Warning => self.warning,
            IconColor::Hex(hex) => rgb(hex & 0x00FF_FFFF),
            IconColor::Adaptive { light, dark } => {
                rgb((if self.is_dark() { dark } else { light }) & 0x00FF_FFFF)
            }
        }
    }

    /// Returns `true` when every frame text/state token reaches 4.5:1 and `accent` reaches 3.0:1
    /// against `frame_color`.
    pub fn frame_contrast_passes(&self, frame_color: Rgba) -> bool {
        contrast_ratio(self.text, frame_color) >= 4.5
            && contrast_ratio(self.text_muted, frame_color) >= 4.5
            && contrast_ratio(self.secondary, frame_color) >= 4.5
            && contrast_ratio(self.danger, frame_color) >= 4.5
            && contrast_ratio(self.warning, frame_color) >= 4.5
            && contrast_ratio(self.accent, frame_color) >= 3.0
    }

    /// Minimum opacity (`0.0..=1.0`) for the `bg` overlay above `pixel` so all frame tokens keep
    /// their required contrast.
    pub fn min_frame_overlay_opacity_for_pixel(&self, pixel: Rgba) -> f32 {
        let under = self.bg.blend(pixel);
        if self.frame_contrast_passes(under) {
            return 0.0;
        }
        let mut lo = 0.0_f32;
        let mut hi = 1.0_f32;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let blended = under.blend(Rgba { a: mid, ..self.bg });
            if self.frame_contrast_passes(blended) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        hi
    }

    /// Minimum `bg` overlay opacity from a pair of extreme pixels (`darkest` and `lightest`).
    pub fn min_frame_overlay_opacity_for_pixels(&self, darkest: Rgba, lightest: Rgba) -> f32 {
        self.min_frame_overlay_opacity_for_pixel(darkest)
            .max(self.min_frame_overlay_opacity_for_pixel(lightest))
    }

    /// Minimum `bg` overlay opacity so every pixel of `rgba` (including saturated hues) passes
    /// the frame contrast rules when overlaid with `self.bg` at that opacity.
    pub fn min_frame_overlay_opacity_for_image(&self, rgba: &image::RgbaImage) -> f32 {
        let mut min_alpha = 0.0_f32;
        for px in rgba.pixels() {
            let pixel = Rgba {
                r: f32::from(px.0[0]) / 255.0,
                g: f32::from(px.0[1]) / 255.0,
                b: f32::from(px.0[2]) / 255.0,
                a: f32::from(px.0[3]) / 255.0,
            };
            let under = self.bg.blend(pixel);
            let blended = under.blend(Rgba {
                a: min_alpha,
                ..self.bg
            });
            if !self.frame_contrast_passes(blended) {
                min_alpha = min_alpha.max(self.min_frame_overlay_opacity_for_pixel(under));
            }
        }
        min_alpha
    }
}

/// WCAG relative luminance of an sRGB color.
pub fn relative_luminance(c: Rgba) -> f32 {
    let channel = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

/// WCAG contrast ratio between two opaque colors (`1.0..=21.0`).
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}
