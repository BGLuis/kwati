//! What the preview panel says about the selection, beside its content.

use std::path::Path;

use gpui::{div, prelude::*, px, Pixels, SharedString};
use kwati_core::{format_date_long, format_size, FileAccess, Location, TimeZone};

use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{space, Fonts, TextRole};
use crate::views::preview_view::MetadataSummary;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoRow {
    pub label: &'static str,
    pub value: SharedString,
    /// Sizes, dates and paths are shown in the monospace font.
    pub is_data: bool,
}

/// The rows of the information table, without those whose value is unknown.
pub fn information_rows<Tz: TimeZone>(
    summary: &MetadataSummary,
    location: &Location,
    home: Option<&Path>,
    tz: &Tz,
) -> Vec<InfoRow> {
    let date = |time| format_date_long(Some(time), tz);
    let access = |access| match access {
        FileAccess::ReadWrite => "Leitura e escrita".to_string(),
        FileAccess::ReadOnly => "Somente leitura".to_string(),
    };
    [
        ("Tipo", Some(summary.kind_label.clone()), false),
        ("Tamanho", summary.size.map(|_| summary.size_text()), true),
        ("Modificado", summary.modified.map(date), true),
        ("Criado", summary.created.map(date), true),
        ("Local", folder_text(location, home), true),
        ("Permissões", summary.access.map(access), false),
    ]
    .into_iter()
    .filter_map(|(label, value, is_data)| {
        Some(InfoRow {
            label,
            value: value?.into(),
            is_data,
        })
    })
    .collect()
}

/// The folder that holds `location`. The home folder of this computer reads `~`.
fn folder_text(location: &Location, home: Option<&Path>) -> Option<String> {
    let folder = location.path().parent()?;
    // An unset or root home would turn every path into one under `~`.
    let home = home.filter(|home| home.parent().is_some());
    let in_home = match (location, home) {
        (Location::Local(_), Some(home)) => folder.strip_prefix(home).ok(),
        _ => None,
    };
    Some(match in_home {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => folder.display().to_string(),
    })
}

/// Shown in place of the preview while several items are selected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionTotals {
    revisions: (u64, u64),
    pub count: usize,
    pub size: Option<SharedString>,
}

impl SelectionTotals {
    /// Recounts only when the selection, listing, or panel visibility changed. Returns whether it
    /// did.
    pub fn refresh(totals: &mut Option<Self>, state: &AppState) -> bool {
        let revisions =
            (state.panels.preview_open && !state.trash_active && state.selection.len() > 1)
                .then(|| (state.listing_revision, state.selection.revision()));
        if totals.as_ref().map(|totals| totals.revisions) == revisions {
            return false;
        }
        *totals = revisions.map(|revisions| Self {
            revisions,
            count: state.selection.len(),
            size: known_total_size(state).map(|bytes| format_size(Some(bytes)).into()),
        });
        true
    }
}

/// The size of the selected files together, folders aside. `None` when only folders are selected
/// or the size of a file is unknown, as on servers that do not list sizes.
fn known_total_size(state: &AppState) -> Option<u64> {
    let mut total = None;
    for location in state.selection.iter() {
        let entry = state.entry_by_path(location.path())?;
        if !entry.is_dir() {
            total = Some(total.unwrap_or(0) + entry.size?);
        }
    }
    total
}

const LABEL_COLUMN: Pixels = px(88.);
/// One height for both fonts, so a value sits on the line of its label.
const ROW_LINE_HEIGHT: Pixels = px(18.);

/// The table of information under the name and the actions.
pub fn information_table(rows: &[InfoRow], theme: &Theme, fonts: &Fonts) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(space::S8)
        .pt(space::S12)
        .border_t_1()
        .border_color(theme.border)
        .child(
            div()
                .text_label()
                .text_color(theme.text_muted)
                .child("Informações"),
        )
        .children(rows.iter().map(|row| {
            div()
                .flex()
                .items_start()
                .text_body()
                .line_height(ROW_LINE_HEIGHT)
                .child(
                    div()
                        .w(LABEL_COLUMN)
                        .flex_none()
                        .text_color(theme.text_muted)
                        .child(row.label),
                )
                .child(
                    div()
                        .debug_selector(|| format!("preview-info-{}", row.label))
                        .flex_1()
                        .min_w_0()
                        .when(row.is_data, |value| value.text_data(fonts))
                        .text_color(theme.text)
                        .child(row.value.clone()),
                )
        }))
}
