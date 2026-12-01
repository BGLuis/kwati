//! Dolphin-style grouping for directory listings (date buckets, name letters, size bands, types).

use std::cmp::Ordering;
use std::time::SystemTime;

use chrono::{DateTime, Datelike, Local, NaiveDate, Weekday};

use crate::{entry_type_sort_key, Entry, SortColumn, SortDirection};

/// A contiguous group of sorted entries sharing the same group heading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryGroup {
    pub label: String,
    pub start: usize,
    pub end: usize,
}

impl EntryGroup {
    pub fn len(&self) -> usize {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum GroupKey {
    Date(DateGroupKey),
    Name(NameGroupKey),
    Size(SizeGroupKey),
    Type(TypeGroupKey),
}

/// Strictly chronological date group keys (oldest to newest).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DateGroupKey {
    Unknown,
    Year(i32),
    Month(i32, u32),
    /// `rank`: 1 = 3 weeks ago, 2 = 2 weeks ago, 3 = 1 week ago.
    WeeksAgo(u8, i32, u32),
    Day(NaiveDate),
    Future(i32, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NameGroupKey {
    Symbols,
    Digits,
    Letter(char),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SizeGroupKey {
    Folders,
    Empty,
    Tiny,
    Small,
    Medium,
    Large,
    Huge,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum TypeGroupKey {
    Folders,
    NoExtension,
    Extension(String),
}

/// Returns today's calendar date in the system's local timezone.
pub fn local_today() -> NaiveDate {
    Local::now().date_naive()
}

/// Converts a [`SystemTime`] to a local calendar [`NaiveDate`].
pub fn system_time_to_local_date(time: SystemTime) -> NaiveDate {
    DateTime::<Local>::from(time).date_naive()
}

fn month_name_pt(month: u32) -> &'static str {
    match month {
        1 => "Janeiro",
        2 => "Fevereiro",
        3 => "Março",
        4 => "Abril",
        5 => "Maio",
        6 => "Junho",
        7 => "Julho",
        8 => "Agosto",
        9 => "Setembro",
        10 => "Outubro",
        11 => "Novembro",
        12 => "Dezembro",
        _ => "",
    }
}

fn weekday_name_pt(weekday: Weekday) -> &'static str {
    match weekday {
        Weekday::Mon => "Segunda-feira",
        Weekday::Tue => "Terça-feira",
        Weekday::Wed => "Quarta-feira",
        Weekday::Thu => "Quinta-feira",
        Weekday::Fri => "Sexta-feira",
        Weekday::Sat => "Sábado",
        Weekday::Sun => "Domingo",
    }
}

fn fold_latin_letter(ch: char) -> char {
    match ch {
        'a'..='z' => ch.to_ascii_uppercase(),
        'A'..='Z' => ch,
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'A',
        'ç' | 'Ç' => 'C',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'E',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'I',
        'ñ' | 'Ñ' => 'N',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => 'O',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'U',
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => 'Y',
        other => other.to_uppercase().next().unwrap_or(other),
    }
}

fn date_group_key<F>(time: Option<SystemTime>, today: NaiveDate, to_date: &F) -> DateGroupKey
where
    F: Fn(SystemTime) -> NaiveDate,
{
    let Some(t) = time else {
        return DateGroupKey::Unknown;
    };
    let date = to_date(t);
    let days_diff = (today - date).num_days();
    if days_diff < 0 {
        DateGroupKey::Future(date.year(), date.month())
    } else if days_diff <= 6 {
        DateGroupKey::Day(date)
    } else if days_diff <= 13 {
        DateGroupKey::WeeksAgo(3, date.year(), date.month())
    } else if days_diff <= 20 {
        DateGroupKey::WeeksAgo(2, date.year(), date.month())
    } else if days_diff <= 27 {
        DateGroupKey::WeeksAgo(1, date.year(), date.month())
    } else if date.year() == today.year() {
        DateGroupKey::Month(date.year(), date.month())
    } else {
        DateGroupKey::Year(date.year())
    }
}

fn date_group_label(key: DateGroupKey, today: NaiveDate) -> String {
    match key {
        DateGroupKey::Unknown => "Sem data".to_string(),
        DateGroupKey::Year(year) => year.to_string(),
        DateGroupKey::Month(year, month) => format!("{}, {}", month_name_pt(month), year),
        DateGroupKey::WeeksAgo(rank, year, month) => {
            let prefix = match rank {
                3 => "Uma semana atrás",
                2 => "Duas semanas atrás",
                _ => "Três semanas atrás",
            };
            format!("{prefix} ({}, {})", month_name_pt(month), year)
        }
        DateGroupKey::Day(date) => {
            let days_diff = (today - date).num_days();
            let prefix = match days_diff {
                0 => "Hoje",
                1 => "Ontem",
                _ => weekday_name_pt(date.weekday()),
            };
            format!(
                "{prefix} ({}, {})",
                month_name_pt(date.month()),
                date.year()
            )
        }
        DateGroupKey::Future(year, month) => {
            format!("Futuro ({}, {})", month_name_pt(month), year)
        }
    }
}

fn name_group_key(entry: &Entry) -> NameGroupKey {
    let name = entry.display_name();
    let Some(first) = name.chars().next() else {
        return NameGroupKey::Symbols;
    };
    if first.is_ascii_digit() {
        NameGroupKey::Digits
    } else if first.is_alphabetic() {
        NameGroupKey::Letter(fold_latin_letter(first))
    } else {
        NameGroupKey::Symbols
    }
}

fn size_group_key(entry: &Entry) -> SizeGroupKey {
    if entry.is_dir {
        return SizeGroupKey::Folders;
    }
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    match entry.size.unwrap_or(0) {
        0 => SizeGroupKey::Empty,
        1..=10_239 => SizeGroupKey::Tiny,
        10_240..MB => SizeGroupKey::Small,
        MB..=104_857_599 => SizeGroupKey::Medium,
        104_857_600..GB => SizeGroupKey::Large,
        _ => SizeGroupKey::Huge,
    }
}

fn type_group_key(entry: &Entry) -> TypeGroupKey {
    if entry.is_dir {
        return TypeGroupKey::Folders;
    }
    match entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
    {
        Some(ext) => TypeGroupKey::Extension(ext.to_ascii_lowercase()),
        None => TypeGroupKey::NoExtension,
    }
}

fn entry_group_key<F>(entry: &Entry, column: SortColumn, today: NaiveDate, to_date: &F) -> GroupKey
where
    F: Fn(SystemTime) -> NaiveDate,
{
    match column {
        SortColumn::Date => GroupKey::Date(date_group_key(entry.modified, today, to_date)),
        SortColumn::Created => GroupKey::Date(date_group_key(entry.created, today, to_date)),
        SortColumn::Accessed => GroupKey::Date(date_group_key(entry.accessed, today, to_date)),
        SortColumn::Name => GroupKey::Name(name_group_key(entry)),
        SortColumn::Size => GroupKey::Size(size_group_key(entry)),
        SortColumn::Type => GroupKey::Type(type_group_key(entry)),
    }
}

fn group_label(key: &GroupKey, today: NaiveDate) -> String {
    match key {
        GroupKey::Date(k) => date_group_label(*k, today),
        GroupKey::Name(NameGroupKey::Symbols) => "Outros".to_string(),
        GroupKey::Name(NameGroupKey::Digits) => "0–9".to_string(),
        GroupKey::Name(NameGroupKey::Letter(ch)) => ch.to_string(),
        GroupKey::Size(SizeGroupKey::Folders) => "Pastas".to_string(),
        GroupKey::Size(SizeGroupKey::Empty) => "Vazio (0 B)".to_string(),
        GroupKey::Size(SizeGroupKey::Tiny) => "Minúsculo (< 10 KB)".to_string(),
        GroupKey::Size(SizeGroupKey::Small) => "Pequeno (10 KB – 1 MB)".to_string(),
        GroupKey::Size(SizeGroupKey::Medium) => "Médio (1 MB – 100 MB)".to_string(),
        GroupKey::Size(SizeGroupKey::Large) => "Grande (100 MB – 1 GB)".to_string(),
        GroupKey::Size(SizeGroupKey::Huge) => "Enorme (> 1 GB)".to_string(),
        GroupKey::Type(TypeGroupKey::Folders) => "Pastas".to_string(),
        GroupKey::Type(TypeGroupKey::NoExtension) => "Sem extensão".to_string(),
        GroupKey::Type(TypeGroupKey::Extension(ext)) => ext.to_ascii_uppercase(),
    }
}

/// Sorts `entries` for grouped display: primary order is the active sort column's group key
/// (respecting `direction`), with `folders_first`, `hidden_last`, and exact column ordering
/// applied inside each group.
pub fn sort_entries_grouped(
    entries: &mut [Entry],
    column: SortColumn,
    direction: SortDirection,
    folders_first: bool,
    hidden_last: bool,
) {
    sort_entries_grouped_with_date(
        entries,
        column,
        direction,
        folders_first,
        hidden_last,
        local_today(),
        system_time_to_local_date,
    );
}

/// Deterministic variant of [`sort_entries_grouped`] that accepts an explicit reference date and
/// timestamp-to-date converter.
pub fn sort_entries_grouped_with_date<F>(
    entries: &mut [Entry],
    column: SortColumn,
    direction: SortDirection,
    folders_first: bool,
    hidden_last: bool,
    today: NaiveDate,
    to_date: F,
) where
    F: Fn(SystemTime) -> NaiveDate,
{
    entries.sort_by(|a, b| {
        let key_a = entry_group_key(a, column, today, &to_date);
        let key_b = entry_group_key(b, column, today, &to_date);
        let group_ord = match direction {
            SortDirection::Ascending => key_a.cmp(&key_b),
            SortDirection::Descending => key_b.cmp(&key_a),
        };
        let dir_ord = if folders_first {
            b.is_dir.cmp(&a.is_dir)
        } else {
            Ordering::Equal
        };
        let hidden_ord = if hidden_last {
            a.is_hidden.cmp(&b.is_hidden)
        } else {
            Ordering::Equal
        };
        group_ord
            .then(dir_ord)
            .then(hidden_ord)
            .then_with(|| {
                let ord = match column {
                    SortColumn::Name => {
                        let a_lower = a.name.to_string_lossy().to_lowercase();
                        let b_lower = b.name.to_string_lossy().to_lowercase();
                        a_lower.cmp(&b_lower)
                    }
                    SortColumn::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
                    SortColumn::Date => a.modified.cmp(&b.modified),
                    SortColumn::Created => a.created.cmp(&b.created),
                    SortColumn::Accessed => a.accessed.cmp(&b.accessed),
                    SortColumn::Type => entry_type_sort_key(a).cmp(&entry_type_sort_key(b)),
                };
                match direction {
                    SortDirection::Ascending => ord,
                    SortDirection::Descending => ord.reverse(),
                }
            })
            .then_with(|| {
                let a_lower = a.name.to_string_lossy().to_lowercase();
                let b_lower = b.name.to_string_lossy().to_lowercase();
                a_lower.cmp(&b_lower)
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// Partitions an already grouped-sorted slice of `entries` into contiguous [`EntryGroup`] ranges.
pub fn build_entry_groups(entries: &[Entry], column: SortColumn) -> Vec<EntryGroup> {
    build_entry_groups_with_date(entries, column, local_today(), system_time_to_local_date)
}

/// Deterministic variant of [`build_entry_groups`] using an explicit reference date and converter.
pub fn build_entry_groups_with_date<F>(
    entries: &[Entry],
    column: SortColumn,
    today: NaiveDate,
    to_date: F,
) -> Vec<EntryGroup>
where
    F: Fn(SystemTime) -> NaiveDate,
{
    let mut groups: Vec<EntryGroup> = Vec::new();
    let mut current_key: Option<GroupKey> = None;

    for (ix, entry) in entries.iter().enumerate() {
        let key = entry_group_key(entry, column, today, &to_date);
        if current_key.as_ref() == Some(&key) {
            if let Some(last) = groups.last_mut() {
                last.end = ix + 1;
            }
        } else {
            let label = group_label(&key, today);
            groups.push(EntryGroup {
                label,
                start: ix,
                end: ix + 1,
            });
            current_key = Some(key);
        }
    }

    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    fn utc_date(t: SystemTime) -> NaiveDate {
        let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        let days = secs.div_euclid(86_400);
        NaiveDate::from_num_days_from_ce_opt((days + 719_163) as i32).unwrap()
    }

    fn time_for_date(y: i32, m: u32, d: u32, hour: u64) -> SystemTime {
        let date = NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap();
        let days = (date - epoch).num_days() as u64;
        UNIX_EPOCH + Duration::from_secs(days * 86_400 + hour * 3600)
    }

    fn file(name: &str, size: u64, modified: Option<SystemTime>) -> Entry {
        let mut e = Entry::new(name.into(), PathBuf::from(name), false).with_size(size);
        if let Some(m) = modified {
            e = e.with_modified(m);
        }
        e
    }

    fn folder(name: &str, modified: Option<SystemTime>) -> Entry {
        let mut e = Entry::new(name.into(), PathBuf::from(name), true);
        if let Some(m) = modified {
            e = e.with_modified(m);
        }
        e
    }

    #[test]
    fn date_groups_match_dolphin_buckets_with_folders_inside_each_group() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(); // Tuesday
        let mut entries = vec![
            file("hoje.png", 10, Some(time_for_date(2026, 12, 1, 12))),
            file("ontem.zip", 10, Some(time_for_date(2026, 11, 30, 10))),
            file("sexta.pdf", 10, Some(time_for_date(2026, 11, 27, 15))),
            file("semana1_file.pdf", 10, Some(time_for_date(2026, 11, 22, 9))),
            folder("semana1_dir", Some(time_for_date(2026, 11, 20, 8))),
            file("semana2.pdf", 10, Some(time_for_date(2026, 11, 15, 9))),
            file("semana3.pdf", 10, Some(time_for_date(2026, 11, 8, 9))),
            file("outubro.pdf", 10, Some(time_for_date(2026, 10, 15, 9))),
            file("antigo.pdf", 10, Some(time_for_date(2025, 6, 1, 9))),
            file("sem_data.txt", 10, None),
        ];

        sort_entries_grouped_with_date(
            &mut entries,
            SortColumn::Date,
            SortDirection::Descending,
            true,
            false,
            today,
            utc_date,
        );
        let groups = build_entry_groups_with_date(&entries, SortColumn::Date, today, utc_date);

        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Hoje (Dezembro, 2026)",
                "Ontem (Novembro, 2026)",
                "Sexta-feira (Novembro, 2026)",
                "Uma semana atrás (Novembro, 2026)",
                "Duas semanas atrás (Novembro, 2026)",
                "Três semanas atrás (Novembro, 2026)",
                "Outubro, 2026",
                "2025",
                "Sem data",
            ]
        );

        // Inside "Uma semana atrás", the folder must come before the file even though the file is newer.
        let week1 = &groups[3];
        assert_eq!(week1.len(), 2);
        assert_eq!(entries[week1.start].display_name(), "semana1_dir");
        assert_eq!(entries[week1.start + 1].display_name(), "semana1_file.pdf");
    }

    #[test]
    fn name_groups_fold_accents_and_put_folders_first_inside_letter() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut entries = vec![
            file("Árvore.txt", 1, None),
            folder("Anexo", None),
            file("01_intro.txt", 1, None),
            file(".hidden", 1, None),
            file("beta.txt", 1, None),
        ];

        sort_entries_grouped_with_date(
            &mut entries,
            SortColumn::Name,
            SortDirection::Ascending,
            true,
            false,
            today,
            utc_date,
        );
        let groups = build_entry_groups_with_date(&entries, SortColumn::Name, today, utc_date);
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, vec!["Outros", "0–9", "A", "B"]);
        assert_eq!(entries[groups[2].start].display_name(), "Anexo");
        assert_eq!(entries[groups[2].start + 1].display_name(), "Árvore.txt");
    }

    #[test]
    fn size_and_type_groups_partition_cleanly() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let mut entries = vec![
            folder("docs", None),
            file("zero.txt", 0, None),
            file("small.pdf", 50_000, None),
            file("big.zip", 50_000_000, None),
            file("noext", 200, None),
        ];

        sort_entries_grouped_with_date(
            &mut entries,
            SortColumn::Size,
            SortDirection::Descending,
            true,
            false,
            today,
            utc_date,
        );
        let size_groups = build_entry_groups_with_date(&entries, SortColumn::Size, today, utc_date);
        let size_labels: Vec<&str> = size_groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            size_labels,
            vec![
                "Médio (1 MB – 100 MB)",
                "Pequeno (10 KB – 1 MB)",
                "Minúsculo (< 10 KB)",
                "Vazio (0 B)",
                "Pastas",
            ]
        );

        sort_entries_grouped_with_date(
            &mut entries,
            SortColumn::Type,
            SortDirection::Ascending,
            true,
            false,
            today,
            utc_date,
        );
        let type_groups = build_entry_groups_with_date(&entries, SortColumn::Type, today, utc_date);
        let type_labels: Vec<&str> = type_groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(
            type_labels,
            vec!["Pastas", "Sem extensão", "PDF", "TXT", "ZIP"]
        );
    }
}
