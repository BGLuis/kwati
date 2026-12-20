use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use image::{ImageFormat, Rgba, RgbaImage};
use kwati_core::{
    inspect_folder_preview, load_folder_preview_thumbnails, render_folder_pile_preview,
    FolderPreviewItem, FolderPreviewItemKind, FolderPreviewPalette, FolderPreviewSummary,
    MAX_FOLDER_PREVIEW_ITEMS, MAX_FOLDER_PREVIEW_THUMBNAILS, MAX_FOLDER_SCAN_ENTRIES,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kwati_folder_preview_test_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_tiny_png(path: &std::path::Path, rgba: [u8; 4]) {
    let img = RgbaImage::from_pixel(16, 16, Rgba(rgba));
    img.save_with_format(path, ImageFormat::Png)
        .expect("save test png");
}

fn make_item(name: &str, kind: FolderPreviewItemKind, ext: Option<&str>) -> FolderPreviewItem {
    let is_dir = matches!(kind, FolderPreviewItemKind::Subfolder);
    FolderPreviewItem {
        name: name.to_owned(),
        path: PathBuf::from(format!("/virtual/{name}")),
        kind,
        ext: ext.map(str::to_owned),
        size: if is_dir { None } else { Some(1024) },
        is_dir,
    }
}

fn non_transparent_pixels(img: &RgbaImage) -> usize {
    img.pixels().filter(|p| p.0[3] > 0).count()
}

#[test]
fn empty_folder_produces_empty_summary_and_transparent_canvas() {
    let dir = TempDir::new("empty");
    let summary = inspect_folder_preview(&dir.path, false).expect("inspect empty dir");

    assert!(summary.items.is_empty());
    assert_eq!(summary.subfolder_count, 0);
    assert_eq!(summary.file_count, 0);
    assert_eq!(summary.total_items, 0);
    assert!(!summary.truncated);

    let rendered = render_folder_pile_preview(
        "/empty",
        &summary,
        160,
        120,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );
    assert_eq!(rendered.dimensions(), (160, 120));
    assert_eq!(non_transparent_pixels(&rendered), 0);
}

// Dotfiles are only hidden by Unix convention; Windows hides by file attribute instead.
#[cfg(unix)]
#[test]
fn hidden_files_are_filtered_unless_requested() {
    let dir = TempDir::new("hidden");
    fs::write(dir.path.join(".secret.txt"), b"hidden").unwrap();
    fs::write(dir.path.join(".env"), b"KEY=1").unwrap();
    fs::create_dir(dir.path.join(".git")).unwrap();
    fs::write(dir.path.join("notes.md"), b"# hello").unwrap();
    fs::create_dir(dir.path.join("docs")).unwrap();

    let hidden_off = inspect_folder_preview(&dir.path, false).expect("inspect without hidden");
    assert_eq!(hidden_off.subfolder_count, 1);
    assert_eq!(hidden_off.file_count, 1);
    assert_eq!(hidden_off.total_items, 2);
    assert!(!hidden_off.truncated);
    assert!(hidden_off.items.iter().all(|i| !i.name.starts_with('.')));

    let hidden_on = inspect_folder_preview(&dir.path, true).expect("inspect with hidden");
    assert_eq!(hidden_on.subfolder_count, 2);
    assert_eq!(hidden_on.file_count, 3);
    assert_eq!(hidden_on.total_items, 5);
    assert!(hidden_on.items.iter().any(|i| i.name.starts_with('.')));
}

#[test]
fn inspection_is_strictly_shallow_and_non_recursive() {
    let dir = TempDir::new("shallow");
    let nested = dir.path.join("nested");
    let deep = nested.join("deep");
    fs::create_dir_all(&deep).unwrap();
    fs::write(nested.join("inner.pdf"), b"%PDF-1.4").unwrap();
    fs::write(deep.join("deep.png"), b"not scanned").unwrap();
    fs::write(dir.path.join("top.txt"), b"top").unwrap();

    let summary = inspect_folder_preview(&dir.path, false).expect("inspect shallow");
    assert_eq!(summary.subfolder_count, 1);
    assert_eq!(summary.file_count, 1);
    assert_eq!(summary.total_items, 2);
    assert!(!summary.truncated);
    assert!(summary.items.iter().any(|i| i.name == "nested"));
    assert!(summary.items.iter().any(|i| i.name == "top.txt"));
    assert!(summary
        .items
        .iter()
        .all(|i| i.name != "inner.pdf" && i.name != "deep.png"));
}

#[test]
fn scan_stops_at_max_entries_and_marks_truncated() {
    let dir = TempDir::new("truncated");
    let total = MAX_FOLDER_SCAN_ENTRIES + 24;
    for i in 0..total {
        fs::write(dir.path.join(format!("item_{i:04}.txt")), b"x").unwrap();
    }

    let summary = inspect_folder_preview(&dir.path, false).expect("inspect large dir");
    assert!(summary.truncated);
    assert_eq!(summary.total_items, MAX_FOLDER_SCAN_ENTRIES);
    assert_eq!(summary.file_count, MAX_FOLDER_SCAN_ENTRIES);
    assert_eq!(summary.items.len(), MAX_FOLDER_PREVIEW_ITEMS);
}

#[test]
fn selects_diverse_representative_items_deterministically() {
    let dir = TempDir::new("diverse");
    for i in 0..10 {
        fs::write(dir.path.join(format!("photo_{i:02}.png")), b"img").unwrap();
    }
    fs::write(dir.path.join("report.pdf"), b"pdf").unwrap();
    fs::write(dir.path.join("backup.zip"), b"zip").unwrap();
    fs::write(dir.path.join("todo.md"), b"md").unwrap();
    fs::write(dir.path.join("app.desktop"), b"[Desktop Entry]").unwrap();
    fs::write(dir.path.join("main.rs"), b"fn main() {}").unwrap();
    fs::create_dir(dir.path.join("assets")).unwrap();

    let first = inspect_folder_preview(&dir.path, false).expect("first inspect");
    let second = inspect_folder_preview(&dir.path, false).expect("second inspect");

    assert_eq!(first, second);
    assert_eq!(first.items.len(), MAX_FOLDER_PREVIEW_ITEMS);

    let kinds: HashSet<FolderPreviewItemKind> = first.items.iter().map(|i| i.kind).collect();
    assert_eq!(kinds.len(), MAX_FOLDER_PREVIEW_ITEMS);
    assert!(kinds.contains(&FolderPreviewItemKind::Image));
    assert!(kinds.contains(&FolderPreviewItemKind::Pdf));
    assert!(kinds.contains(&FolderPreviewItemKind::Executable));
    assert!(kinds.contains(&FolderPreviewItemKind::Archive));
    assert!(kinds.contains(&FolderPreviewItemKind::Subfolder));
    assert!(
        kinds.contains(&FolderPreviewItemKind::Document)
            || kinds.contains(&FolderPreviewItemKind::Note)
    );
}

#[test]
fn render_layout_is_deterministic_per_dir_key_and_varies_across_keys() {
    let summary = FolderPreviewSummary {
        items: vec![
            make_item("photo.jpg", FolderPreviewItemKind::Image, Some("jpg")),
            make_item("spec.pdf", FolderPreviewItemKind::Pdf, Some("pdf")),
            make_item("notes.md", FolderPreviewItemKind::Note, Some("md")),
            make_item("bundle.zip", FolderPreviewItemKind::Archive, Some("zip")),
            make_item("sub", FolderPreviewItemKind::Subfolder, None),
            make_item("main.rs", FolderPreviewItemKind::Code, Some("rs")),
        ],
        subfolder_count: 1,
        file_count: 5,
        total_items: 6,
        truncated: false,
    };

    let a1 = render_folder_pile_preview(
        "/home/user/projects",
        &summary,
        180,
        140,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );
    let a2 = render_folder_pile_preview(
        "/home/user/projects",
        &summary,
        180,
        140,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );
    let b = render_folder_pile_preview(
        "/home/user/downloads",
        &summary,
        180,
        140,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );

    assert_eq!(a1.as_raw(), a2.as_raw());
    assert_ne!(a1.as_raw(), b.as_raw());
}

#[test]
fn light_and_dark_renders_are_bounded_transparent_at_corners_and_non_empty() {
    let summary = FolderPreviewSummary {
        items: vec![
            make_item("vacation.png", FolderPreviewItemKind::Image, Some("png")),
            make_item("invoice.pdf", FolderPreviewItemKind::Pdf, Some("pdf")),
            make_item(
                "deck.pptx",
                FolderPreviewItemKind::Presentation,
                Some("pptx"),
            ),
            make_item(
                "budget.xlsx",
                FolderPreviewItemKind::Spreadsheet,
                Some("xlsx"),
            ),
            make_item("archive.7z", FolderPreviewItemKind::Archive, Some("7z")),
            make_item(
                "app.desktop",
                FolderPreviewItemKind::Executable,
                Some("desktop"),
            ),
        ],
        subfolder_count: 0,
        file_count: 6,
        total_items: 6,
        truncated: false,
    };

    let light = render_folder_pile_preview(
        "/tmp/pile",
        &summary,
        192,
        152,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );
    let dark = render_folder_pile_preview(
        "/tmp/pile",
        &summary,
        192,
        152,
        FolderPreviewPalette::dark(),
        &HashMap::new(),
    );

    assert_eq!(light.dimensions(), (192, 152));
    assert_eq!(dark.dimensions(), (192, 152));
    assert!(non_transparent_pixels(&light) > 2_000);
    assert!(non_transparent_pixels(&dark) > 2_000);
    assert_ne!(light.as_raw(), dark.as_raw());

    for img in [&light, &dark] {
        assert_eq!(img.get_pixel(0, 0).0[3], 0);
        assert_eq!(img.get_pixel(191, 0).0[3], 0);
        assert_eq!(img.get_pixel(0, 151).0[3], 0);
        assert_eq!(img.get_pixel(191, 151).0[3], 0);
    }

    // Zero dimensions do not panic.
    let zero = render_folder_pile_preview(
        "/tmp/pile",
        &summary,
        0,
        0,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );
    assert_eq!(zero.dimensions(), (0, 0));
}

#[test]
fn embedded_item_thumbnails_visibly_change_rendered_pile() {
    let img_item = make_item("cover.png", FolderPreviewItemKind::Image, Some("png"));
    let pdf_item = make_item("flyer.pdf", FolderPreviewItemKind::Pdf, Some("pdf"));
    let app_item = make_item("tool.exe", FolderPreviewItemKind::Executable, Some("exe"));
    let summary = FolderPreviewSummary {
        items: vec![img_item.clone(), pdf_item.clone(), app_item.clone()],
        subfolder_count: 0,
        file_count: 3,
        total_items: 3,
        truncated: false,
    };

    let without_thumbs = render_folder_pile_preview(
        "/tmp/thumbs",
        &summary,
        160,
        140,
        FolderPreviewPalette::light(),
        &HashMap::new(),
    );

    let mut thumbs = HashMap::new();
    thumbs.insert(
        img_item.path.clone(),
        RgbaImage::from_pixel(32, 32, Rgba([220, 40, 180, 255])),
    );
    thumbs.insert(
        pdf_item.path.clone(),
        RgbaImage::from_pixel(32, 42, Rgba([30, 180, 230, 255])),
    );
    thumbs.insert(
        app_item.path.clone(),
        RgbaImage::from_pixel(32, 32, Rgba([60, 210, 90, 255])),
    );

    let with_thumbs = render_folder_pile_preview(
        "/tmp/thumbs",
        &summary,
        160,
        140,
        FolderPreviewPalette::light(),
        &thumbs,
    );

    assert_ne!(without_thumbs.as_raw(), with_thumbs.as_raw());
}

#[test]
fn load_folder_preview_thumbnails_caps_at_four_visual_items() {
    let dir = TempDir::new("thumb_cap");
    for i in 0..6 {
        write_tiny_png(
            &dir.path.join(format!("img_{i}.png")),
            [40 * i as u8, 120, 200, 255],
        );
    }

    let summary = inspect_folder_preview(&dir.path, false).expect("inspect images");
    assert_eq!(summary.items.len(), MAX_FOLDER_PREVIEW_ITEMS);

    let thumbs = load_folder_preview_thumbnails(&summary, 64);
    assert_eq!(thumbs.len(), MAX_FOLDER_PREVIEW_THUMBNAILS);
    assert!(thumbs
        .values()
        .all(|img| img.width() <= 64 && img.height() <= 64));
}

#[test]
fn all_item_kinds_render_without_panicking_in_both_themes() {
    let all_items = [
        make_item("a.png", FolderPreviewItemKind::Image, Some("png")),
        make_item("b.pdf", FolderPreviewItemKind::Pdf, Some("pdf")),
        make_item("c.docx", FolderPreviewItemKind::Document, Some("docx")),
        make_item("d.txt", FolderPreviewItemKind::Note, Some("txt")),
        make_item("e.xlsx", FolderPreviewItemKind::Spreadsheet, Some("xlsx")),
        make_item("f.pptx", FolderPreviewItemKind::Presentation, Some("pptx")),
        make_item("g.tar", FolderPreviewItemKind::Archive, Some("tar")),
        make_item("h.exe", FolderPreviewItemKind::Executable, Some("exe")),
        make_item("i.rs", FolderPreviewItemKind::Code, Some("rs")),
        make_item("j.toml", FolderPreviewItemKind::Config, Some("toml")),
        make_item("k.mp3", FolderPreviewItemKind::Audio, Some("mp3")),
        make_item("l.mp4", FolderPreviewItemKind::Video, Some("mp4")),
        make_item("m_dir", FolderPreviewItemKind::Subfolder, None),
        make_item("n.binx", FolderPreviewItemKind::Other, Some("binx")),
    ];

    for chunk in all_items.chunks(6) {
        let summary = FolderPreviewSummary {
            items: chunk.to_vec(),
            subfolder_count: 0,
            file_count: chunk.len(),
            total_items: chunk.len(),
            truncated: false,
        };
        for palette in [FolderPreviewPalette::light(), FolderPreviewPalette::dark()] {
            let img =
                render_folder_pile_preview("/all", &summary, 140, 120, palette, &HashMap::new());
            assert_eq!(img.dimensions(), (140, 120));
            assert!(non_transparent_pixels(&img) > 0);
        }
    }
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed_or_thumbnailed() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlinks");
    let target_dir = dir.path.join("real_dir");
    fs::create_dir(&target_dir).unwrap();
    let target_png = dir.path.join("real.png");
    write_tiny_png(&target_png, [20, 180, 90, 255]);

    symlink(
        dir.path.join("missing_target"),
        dir.path.join("broken_link"),
    )
    .unwrap();
    symlink(&target_dir, dir.path.join("dir_link")).unwrap();
    symlink(&target_png, dir.path.join("img_link.png")).unwrap();

    let summary = inspect_folder_preview(&dir.path, false).expect("inspect with symlinks");
    assert_eq!(summary.total_items, 5);
    assert_eq!(summary.subfolder_count, 1);
    assert_eq!(summary.file_count, 4);

    let broken = summary
        .items
        .iter()
        .find(|i| i.name == "broken_link")
        .expect("broken link present");
    assert!(!broken.is_dir);
    assert_eq!(broken.size, None);
    assert_eq!(broken.kind, FolderPreviewItemKind::Other);

    let dir_link = summary
        .items
        .iter()
        .find(|i| i.name == "dir_link")
        .expect("dir link present");
    assert!(!dir_link.is_dir);
    assert_eq!(dir_link.size, None);

    let img_link = summary
        .items
        .iter()
        .find(|i| i.name == "img_link.png")
        .expect("image symlink present");
    assert_eq!(img_link.size, None);

    let thumbs = load_folder_preview_thumbnails(&summary, 64);
    assert!(thumbs.contains_key(&target_png));
    assert!(!thumbs.contains_key(&dir.path.join("img_link.png")));
}
