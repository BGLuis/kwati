use std::path::{Path, PathBuf};

use image::{Rgba, RgbaImage};
use kwati_core::thumbnail::{
    generate_frame_background, generate_preview_image, generate_thumbnail,
    parse_thumbnail_extensions, wants_thumbnail, MAX_FRAME_IMAGE_BYTES,
    SUPPORTED_THUMBNAIL_EXTENSIONS,
};
use kwati_core::Settings;

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("kwati_test_{}_{}_{}", name, std::process::id(), id));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("failed to create test dir");
        Self { path }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const RED: Rgba<u8> = Rgba([255, 0, 0, 255]);
const BLUE: Rgba<u8> = Rgba([0, 0, 255, 255]);

/// A one-page PDF of `width` × `height` points whose left half is filled blue.
fn write_pdf(path: &Path, width: u32, height: u32) {
    let content = format!("0 0 1 rg 0 0 {} {height} re f", width / 2);
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R >>"),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    let xref_at = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    std::fs::write(path, pdf).unwrap();
}

fn assert_close(actual: &Rgba<u8>, expected: Rgba<u8>) {
    let close = actual
        .0
        .iter()
        .zip(expected.0)
        .all(|(a, e)| a.abs_diff(e) <= 8);
    assert!(close, "pixel {actual:?} is not close to {expected:?}");
}

#[test]
fn raster_thumbnail_fits_the_box_and_keeps_aspect_and_content() {
    let dir = TestDir::new("thumb_raster");
    let mut source = RgbaImage::from_pixel(800, 400, BLUE);
    for (x, _, pixel) in source.enumerate_pixels_mut() {
        if x < 400 {
            *pixel = RED;
        }
    }
    let path = dir.file("photo.png");
    source.save(&path).unwrap();

    let thumb = generate_thumbnail(&path, 100).unwrap();
    assert_eq!(thumb.dimensions(), (100, 50));
    assert_close(thumb.get_pixel(10, 25), RED);
    assert_close(thumb.get_pixel(90, 25), BLUE);
}

#[test]
fn raster_format_comes_from_content_not_extension() {
    let dir = TestDir::new("thumb_mislabeled");
    let path = dir.file("actually-png.jpg");
    RgbaImage::from_pixel(20, 20, RED)
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();
    assert!(generate_thumbnail(&path, 10).is_ok());
}

#[test]
fn svg_thumbnail_scales_vector_to_the_box() {
    let dir = TestDir::new("thumb_svg");
    let path = dir.file("logo.svg");
    std::fs::write(
        &path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#0000ff"/></svg>"##,
    )
    .unwrap();

    let thumb = generate_thumbnail(&path, 40).unwrap();
    assert_eq!(thumb.dimensions(), (40, 20));
    assert_close(thumb.get_pixel(5, 10), BLUE);
    assert_eq!(
        thumb.get_pixel(35, 10).0[3],
        0,
        "uncovered area stays transparent"
    );
}

#[test]
fn pdf_thumbnail_renders_first_page_on_white() {
    let dir = TestDir::new("thumb_pdf");
    let path = dir.file("report.pdf");
    write_pdf(&path, 200, 100);

    let thumb = generate_thumbnail(&path, 64).unwrap();
    assert_eq!(thumb.dimensions(), (64, 32));
    assert_close(thumb.get_pixel(8, 16), BLUE);
    assert_close(thumb.get_pixel(56, 16), Rgba([255, 255, 255, 255]));
}

#[test]
fn corrupt_files_fail_instead_of_panicking() {
    let dir = TestDir::new("thumb_corrupt");
    for name in ["broken.png", "broken.svg", "broken.pdf"] {
        let path = dir.file(name);
        std::fs::write(&path, b"definitely not an image").unwrap();
        assert!(generate_thumbnail(&path, 64).is_err(), "{name}");
    }
    assert!(generate_thumbnail(&dir.file("missing.png"), 64).is_err());
}

#[test]
fn wants_thumbnail_honours_every_setting() {
    let mut settings = Settings::default();
    let photo = Path::new("/pics/Photo.JPG");
    let small = Some(1024);

    assert!(wants_thumbnail(&settings, photo, small, false));
    assert!(
        !wants_thumbnail(&settings, Path::new("/docs/notes.txt"), small, false),
        "extension not in the list"
    );
    assert!(
        !wants_thumbnail(&settings, Path::new("/pics/noext"), small, false),
        "no extension"
    );
    assert!(
        !wants_thumbnail(&settings, photo, None, false),
        "unknown size cannot be bounded"
    );

    let limit = u64::from(settings.thumbnail_max_file_size_mb) * 1024 * 1024;
    assert!(wants_thumbnail(&settings, photo, Some(limit), false));
    assert!(!wants_thumbnail(&settings, photo, Some(limit + 1), false));

    assert!(
        !wants_thumbnail(&settings, photo, small, true),
        "remote is opt-in"
    );
    settings.thumbnail_remote_enabled = true;
    assert!(wants_thumbnail(&settings, photo, small, true));

    settings.set_thumbnail_extensions("png").unwrap();
    assert!(!wants_thumbnail(&settings, photo, small, false));

    settings.set_thumbnail_extensions("jpg").unwrap();
    settings.thumbnails_enabled = false;
    assert!(!wants_thumbnail(&settings, photo, small, false));
}

#[test]
fn parse_extensions_normalizes_and_reports_unsupported() {
    assert_eq!(
        parse_thumbnail_extensions(" PNG,.jpg  png\tpdf ,, "),
        Ok(vec!["png".into(), "jpg".into(), "pdf".into()])
    );
    assert_eq!(parse_thumbnail_extensions(""), Ok(Vec::new()));
    assert_eq!(
        parse_thumbnail_extensions("png, HEIC, mp4, heic"),
        Err(vec!["heic".into(), "mp4".into()])
    );
    for ext in SUPPORTED_THUMBNAIL_EXTENSIONS {
        assert_eq!(parse_thumbnail_extensions(ext), Ok(vec![ext.to_string()]));
    }
}

#[test]
fn svg_zero_size_and_excessive_complexity_are_rejected() {
    let dir = TestDir::new("thumb_svg_limits");

    let zero_svg = dir.file("zero.svg");
    std::fs::write(
        &zero_svg,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0"><rect width="1" height="1"/></svg>"##,
    )
    .unwrap();
    assert!(generate_thumbnail(&zero_svg, 64).is_err());

    let mut complex =
        String::from(r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">"##);
    for i in 0..10_005 {
        complex.push_str(&format!(
            r#"<rect x="{}" y="0" width="1" height="1"/>"#,
            i % 100
        ));
    }
    complex.push_str("</svg>");
    let complex_svg = dir.file("complex.svg");
    std::fs::write(&complex_svg, complex).unwrap();
    assert!(generate_thumbnail(&complex_svg, 64).is_err());
}

#[test]
fn preview_image_downscales_large_images_without_upscaling_small_ones() {
    let dir = TestDir::new("preview_image_bounds");

    let small_path = dir.file("small.png");
    RgbaImage::from_pixel(16, 16, RED)
        .save(&small_path)
        .unwrap();
    let small_preview = generate_preview_image(&small_path, 1024).unwrap();
    assert_eq!(small_preview.dimensions(), (16, 16));

    let large_path = dir.file("large.png");
    RgbaImage::from_pixel(2000, 1000, BLUE)
        .save(&large_path)
        .unwrap();
    let large_preview = generate_preview_image(&large_path, 1024).unwrap();
    assert_eq!(large_preview.dimensions(), (1024, 512));
}

#[test]
fn frame_background_downscales_to_max_px_and_blurs() {
    let dir = TestDir::new("frame_bg_blur");
    let mut source = RgbaImage::from_pixel(2048, 1024, Rgba([255, 255, 255, 255]));
    for (x, _, pixel) in source.enumerate_pixels_mut() {
        if x < 1024 {
            *pixel = Rgba([0, 0, 0, 255]);
        }
    }
    let path = dir.file("split.png");
    source.save(&path).unwrap();

    let blurred = generate_frame_background(&path, 1024, 24.0).unwrap();
    assert_eq!(blurred.dimensions(), (1024, 512));
    // A blurred edge at the center seam blends black and white into mid-gray rather than a hard jump.
    let center = blurred.get_pixel(512, 256).0;
    assert!(
        center[0] > 40 && center[0] < 215,
        "expected blurred seam pixel, got {center:?}"
    );
}

#[test]
fn frame_background_rejects_missing_oversized_directory_and_non_image() {
    let dir = TestDir::new("frame_bg_reject");

    assert!(generate_frame_background(&dir.file("missing.png"), 1024, 24.0).is_err());
    assert!(generate_frame_background(&dir.path, 1024, 24.0).is_err());

    let text_file = dir.file("notes.txt");
    std::fs::write(&text_file, b"not an image").unwrap();
    assert!(generate_frame_background(&text_file, 1024, 24.0).is_err());

    let oversized = dir.file("huge.png");
    RgbaImage::from_pixel(1, 1, RED).save(&oversized).unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&oversized)
        .unwrap();
    f.set_len(MAX_FRAME_IMAGE_BYTES + 1).unwrap();
    let err = generate_frame_background(&oversized, 1024, 24.0).unwrap_err();
    assert!(
        err.to_string().contains("50 MB"),
        "expected size limit error, got: {err}"
    );
}

#[test]
fn frame_background_handles_transparent_and_tiny_images() {
    let dir = TestDir::new("frame_bg_alpha");

    let tiny = dir.file("tiny.png");
    RgbaImage::from_pixel(1, 1, RED).save(&tiny).unwrap();
    let out_tiny = generate_frame_background(&tiny, 1024, 24.0).unwrap();
    assert_eq!(out_tiny.dimensions(), (1, 1));
    assert_close(out_tiny.get_pixel(0, 0), RED);

    let mut alpha_img = RgbaImage::from_pixel(32, 32, Rgba([0, 0, 0, 0]));
    for y in 8..24 {
        for x in 8..24 {
            alpha_img.put_pixel(x, y, Rgba([200, 50, 50, 255]));
        }
    }
    let alpha_path = dir.file("alpha.png");
    alpha_img.save(&alpha_path).unwrap();
    let out_alpha = generate_frame_background(&alpha_path, 1024, 4.0).unwrap();
    assert_eq!(out_alpha.dimensions(), (32, 32));
    // Transparent border stays clean without opaque dark artifacts where alpha is 0.
    assert_eq!(out_alpha.get_pixel(0, 0).0[3], 0);
}

/// Builds a minimal 32bpp DIB `RT_ICON` payload (BITMAPINFOHEADER + bottom-up BGRA XOR + AND).
fn dib_icon_payload(size: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&0u32.to_le_bytes()); // biSizeImage = 0
    out.extend_from_slice(&[0u8; 16]); // pels/m + colors used/important
    let [r, g, b, a] = rgba;
    for _ in 0..(size * size) {
        out.extend_from_slice(&[b, g, r, a]);
    }
    let and_stride = size.div_ceil(32) * 4;
    out.resize(out.len() + (and_stride * size) as usize, 0);
    out
}

/// Builds a minimal valid PE32 or PE32+ file whose `.rsrc` contains one `RT_GROUP_ICON` and
/// the given `(icon_id, width, height, bit_count, payload)` `RT_ICON` resources.
fn build_pe_with_icons(pe32_plus: bool, icons: &[(u16, u8, u8, u16, Vec<u8>)]) -> Vec<u8> {
    let rsrc_rva: u32 = 0x2000;
    let rsrc_file_off: u32 = 0x200;

    // Resource layout:
    //   0x00: root dir (2 ID entries: RT_ICON=3, RT_GROUP_ICON=14)
    //   0x20: RT_ICON dir (icons.len() entries)
    //   ... : RT_GROUP_ICON dir (1 named entry: IDR_MAINFRAME)
    //   ... : lang dirs + data entries + string + GRPICONDIR + payloads
    let mut rsrc = vec![0u8; 0x20];
    let write_dir_hdr = |buf: &mut [u8], off: usize, named: u16, ids: u16| {
        buf[off + 12..off + 14].copy_from_slice(&named.to_le_bytes());
        buf[off + 14..off + 16].copy_from_slice(&ids.to_le_bytes());
    };
    let write_dir_entry = |buf: &mut [u8], off: usize, name_or_id: u32, val: u32| {
        buf[off..off + 4].copy_from_slice(&name_or_id.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&val.to_le_bytes());
    };
    let alloc_zeroed = |buf: &mut Vec<u8>, len: usize| -> u32 {
        let off = buf.len() as u32;
        buf.resize(buf.len() + len, 0);
        off
    };

    const SUBDIR: u32 = 0x8000_0000;
    write_dir_hdr(&mut rsrc, 0, 0, 2);

    let icon_dir_off = alloc_zeroed(&mut rsrc, 16 + icons.len() * 8);
    write_dir_entry(&mut rsrc, 16, 3, SUBDIR | icon_dir_off);
    write_dir_hdr(&mut rsrc, icon_dir_off as usize, 0, icons.len() as u16);

    let group_dir_off = alloc_zeroed(&mut rsrc, 16 + 8);
    write_dir_entry(&mut rsrc, 24, 14, SUBDIR | group_dir_off);
    write_dir_hdr(&mut rsrc, group_dir_off as usize, 1, 0);

    // Named entry "IDR_MAINFRAME"
    let name_off = rsrc.len() as u32;
    let name_utf16: Vec<u16> = "IDR_MAINFRAME".encode_utf16().collect();
    rsrc.extend_from_slice(&(name_utf16.len() as u16).to_le_bytes());
    for unit in name_utf16 {
        rsrc.extend_from_slice(&unit.to_le_bytes());
    }
    if !rsrc.len().is_multiple_of(4) {
        rsrc.resize(rsrc.len() + (4 - rsrc.len() % 4), 0);
    }

    let group_lang_off = alloc_zeroed(&mut rsrc, 24);
    write_dir_entry(
        &mut rsrc,
        group_dir_off as usize + 16,
        SUBDIR | name_off,
        SUBDIR | group_lang_off,
    );
    write_dir_hdr(&mut rsrc, group_lang_off as usize, 0, 1);

    let group_data_entry_off = alloc_zeroed(&mut rsrc, 16);
    write_dir_entry(
        &mut rsrc,
        group_lang_off as usize + 16,
        1033,
        group_data_entry_off,
    );

    let grp_off = rsrc.len() as u32;
    let mut grp = Vec::new();
    grp.extend_from_slice(&0u16.to_le_bytes());
    grp.extend_from_slice(&1u16.to_le_bytes());
    grp.extend_from_slice(&(icons.len() as u16).to_le_bytes());
    for (id, w, h, bpp, payload) in icons {
        grp.push(*w);
        grp.push(*h);
        grp.push(0);
        grp.push(0);
        grp.extend_from_slice(&1u16.to_le_bytes());
        grp.extend_from_slice(&bpp.to_le_bytes());
        grp.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        grp.extend_from_slice(&id.to_le_bytes());
    }
    rsrc.extend_from_slice(&grp);
    rsrc[group_data_entry_off as usize..group_data_entry_off as usize + 4]
        .copy_from_slice(&(rsrc_rva + grp_off).to_le_bytes());
    rsrc[group_data_entry_off as usize + 4..group_data_entry_off as usize + 8]
        .copy_from_slice(&(grp.len() as u32).to_le_bytes());

    for (ix, (id, _, _, _, payload)) in icons.iter().enumerate() {
        let lang_off = alloc_zeroed(&mut rsrc, 24);
        write_dir_entry(
            &mut rsrc,
            icon_dir_off as usize + 16 + ix * 8,
            u32::from(*id),
            SUBDIR | lang_off,
        );
        write_dir_hdr(&mut rsrc, lang_off as usize, 0, 1);
        let data_entry_off = alloc_zeroed(&mut rsrc, 16);
        write_dir_entry(&mut rsrc, lang_off as usize + 16, 1033, data_entry_off);

        let payload_off = rsrc.len() as u32;
        rsrc.extend_from_slice(payload);
        rsrc[data_entry_off as usize..data_entry_off as usize + 4]
            .copy_from_slice(&(rsrc_rva + payload_off).to_le_bytes());
        rsrc[data_entry_off as usize + 4..data_entry_off as usize + 8]
            .copy_from_slice(&(payload.len() as u32).to_le_bytes());
    }

    let mut exe = vec![0u8; rsrc_file_off as usize + rsrc.len()];
    exe[0..2].copy_from_slice(b"MZ");
    let pe_off = 0x80usize;
    exe[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
    exe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
    // COFF header
    exe[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    let opt_size: usize = if pe32_plus { 240 } else { 224 };
    exe[pe_off + 20..pe_off + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());
    // Optional header
    let opt_off = pe_off + 24;
    let opt_magic: u16 = if pe32_plus { 0x20b } else { 0x10b };
    exe[opt_off..opt_off + 2].copy_from_slice(&opt_magic.to_le_bytes());
    let (num_dirs_off, data_dirs_off) = if pe32_plus { (108, 112) } else { (92, 96) };
    exe[opt_off + num_dirs_off..opt_off + num_dirs_off + 4].copy_from_slice(&16u32.to_le_bytes());
    let rsrc_dd_off = opt_off + data_dirs_off + 2 * 8;
    exe[rsrc_dd_off..rsrc_dd_off + 4].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[rsrc_dd_off + 4..rsrc_dd_off + 8].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    // Section header: .rsrc
    let sec_off = opt_off + opt_size;
    exe[sec_off..sec_off + 5].copy_from_slice(b".rsrc");
    exe[sec_off + 8..sec_off + 12].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 12..sec_off + 16].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[sec_off + 16..sec_off + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 20..sec_off + 24].copy_from_slice(&rsrc_file_off.to_le_bytes());
    exe[rsrc_file_off as usize..rsrc_file_off as usize + rsrc.len()].copy_from_slice(&rsrc);
    exe
}

#[test]
fn exe_thumbnail_extracts_dib_and_png_pe_icons_and_picks_best_size() {
    let dir = TestDir::new("thumb_exe");

    // PE32+ with a 256x256 32bpp DIB icon (matching the layout used by NW.js Game.exe).
    let dib_256 = dib_icon_payload(256, [255, 0, 0, 200]);
    let pe64 = dir.file("game.exe");
    std::fs::write(&pe64, build_pe_with_icons(true, &[(1, 0, 0, 32, dib_256)])).unwrap();
    let thumb64 = generate_thumbnail(&pe64, 64).unwrap();
    assert_eq!(thumb64.dimensions(), (64, 64));
    assert_close(thumb64.get_pixel(32, 32), Rgba([255, 0, 0, 200]));

    // PE32 with a small 16x16 DIB icon and a 64x64 PNG icon: max_px=48 picks the 64x64 PNG.
    let small_dib = dib_icon_payload(16, [255, 0, 0, 255]);
    let mut png_buf = std::io::Cursor::new(Vec::new());
    RgbaImage::from_pixel(64, 64, BLUE)
        .write_to(&mut png_buf, image::ImageFormat::Png)
        .unwrap();
    let pe32 = dir.file("app.exe");
    std::fs::write(
        &pe32,
        build_pe_with_icons(
            false,
            &[
                (1, 16, 16, 32, small_dib),
                (2, 64, 64, 32, png_buf.into_inner()),
            ],
        ),
    )
    .unwrap();
    let thumb32 = generate_thumbnail(&pe32, 48).unwrap();
    assert_eq!(thumb32.dimensions(), (48, 48));
    assert_close(thumb32.get_pixel(24, 24), BLUE);

    // Invalid/non-PE executables fail cleanly.
    let broken = dir.file("broken.exe");
    std::fs::write(&broken, b"not a pe file").unwrap();
    assert!(generate_thumbnail(&broken, 64).is_err());
    let truncated = dir.file("truncated.exe");
    std::fs::write(&truncated, b"MZ\x00\x00").unwrap();
    assert!(generate_thumbnail(&truncated, 64).is_err());
}

#[test]
fn wants_thumbnail_skips_size_limit_only_for_local_exe() {
    let mut settings = Settings::default();
    settings.thumbnail_remote_enabled = true;
    let over_limit = Some(u64::from(settings.thumbnail_max_file_size_mb) * 1024 * 1024 + 1);

    for ext in ["exe", "dll", "scr", "mun"] {
        let path = format!("/games/big-tool.{ext}");
        let p = Path::new(&path);
        assert!(wants_thumbnail(&settings, p, over_limit, false), "{ext}");
        assert!(!wants_thumbnail(&settings, p, over_limit, true), "{ext}");
        assert!(!wants_thumbnail(&settings, p, None, false), "{ext}");
    }
    assert!(!wants_thumbnail(
        &settings,
        Path::new("/pics/big.png"),
        over_limit,
        false
    ));
}

/// Builds a PE32+ file with multiple `RT_GROUP_ICON` entries in the exact given physical order.
/// Each group is `(Option<name>, numeric_id, icon_id, payload)`.
fn build_pe_with_groups(groups: &[(Option<&str>, u32, u16, Vec<u8>)]) -> Vec<u8> {
    let rsrc_rva: u32 = 0x2000;
    let rsrc_file_off: u32 = 0x200;
    const SUBDIR: u32 = 0x8000_0000;

    let mut rsrc = vec![0u8; 0x20];
    let write_dir_hdr = |buf: &mut [u8], off: usize, named: u16, ids: u16| {
        buf[off + 12..off + 14].copy_from_slice(&named.to_le_bytes());
        buf[off + 14..off + 16].copy_from_slice(&ids.to_le_bytes());
    };
    let write_dir_entry = |buf: &mut [u8], off: usize, name_or_id: u32, val: u32| {
        buf[off..off + 4].copy_from_slice(&name_or_id.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&val.to_le_bytes());
    };
    let alloc = |buf: &mut Vec<u8>, len: usize| -> u32 {
        let off = buf.len() as u32;
        buf.resize(buf.len() + len, 0);
        off
    };

    write_dir_hdr(&mut rsrc, 0, 0, 2);
    let icon_dir_off = alloc(&mut rsrc, 16 + groups.len() * 8);
    let group_dir_off = alloc(&mut rsrc, 16 + groups.len() * 8);
    write_dir_entry(&mut rsrc, 16, 3, SUBDIR | icon_dir_off);
    write_dir_entry(&mut rsrc, 24, 14, SUBDIR | group_dir_off);

    let named_count = groups.iter().filter(|g| g.0.is_some()).count() as u16;
    let id_count = groups.len() as u16 - named_count;
    write_dir_hdr(&mut rsrc, icon_dir_off as usize, 0, groups.len() as u16);
    write_dir_hdr(&mut rsrc, group_dir_off as usize, named_count, id_count);

    for (ix, (name, numeric_id, icon_id, payload)) in groups.iter().enumerate() {
        let name_or_id = if let Some(s) = name {
            let str_off = rsrc.len() as u32;
            let units: Vec<u16> = s.encode_utf16().collect();
            rsrc.extend_from_slice(&(units.len() as u16).to_le_bytes());
            for u in units {
                rsrc.extend_from_slice(&u.to_le_bytes());
            }
            if !rsrc.len().is_multiple_of(4) {
                rsrc.resize(rsrc.len() + (4 - rsrc.len() % 4), 0);
            }
            SUBDIR | str_off
        } else {
            *numeric_id
        };

        let group_lang_off = alloc(&mut rsrc, 24);
        let group_data_off = alloc(&mut rsrc, 16);
        write_dir_entry(
            &mut rsrc,
            group_dir_off as usize + 16 + ix * 8,
            name_or_id,
            SUBDIR | group_lang_off,
        );
        write_dir_hdr(&mut rsrc, group_lang_off as usize, 0, 1);
        write_dir_entry(
            &mut rsrc,
            group_lang_off as usize + 16,
            1033,
            group_data_off,
        );

        let mut grp = Vec::new();
        grp.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
        grp.extend_from_slice(&[32, 32, 0, 0, 1, 0, 32, 0]);
        grp.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        grp.extend_from_slice(&icon_id.to_le_bytes());
        let grp_off = rsrc.len() as u32;
        rsrc.extend_from_slice(&grp);
        rsrc[group_data_off as usize..group_data_off as usize + 4]
            .copy_from_slice(&(rsrc_rva + grp_off).to_le_bytes());
        rsrc[group_data_off as usize + 4..group_data_off as usize + 8]
            .copy_from_slice(&(grp.len() as u32).to_le_bytes());

        let icon_lang_off = alloc(&mut rsrc, 24);
        let icon_data_off = alloc(&mut rsrc, 16);
        write_dir_entry(
            &mut rsrc,
            icon_dir_off as usize + 16 + ix * 8,
            u32::from(*icon_id),
            SUBDIR | icon_lang_off,
        );
        write_dir_hdr(&mut rsrc, icon_lang_off as usize, 0, 1);
        write_dir_entry(&mut rsrc, icon_lang_off as usize + 16, 1033, icon_data_off);

        let payload_off = rsrc.len() as u32;
        rsrc.extend_from_slice(payload);
        rsrc[icon_data_off as usize..icon_data_off as usize + 4]
            .copy_from_slice(&(rsrc_rva + payload_off).to_le_bytes());
        rsrc[icon_data_off as usize + 4..icon_data_off as usize + 8]
            .copy_from_slice(&(payload.len() as u32).to_le_bytes());
    }

    let mut exe = vec![0u8; rsrc_file_off as usize + rsrc.len()];
    exe[0..2].copy_from_slice(b"MZ");
    let pe_off = 0x80usize;
    exe[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
    exe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
    exe[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes());
    exe[pe_off + 20..pe_off + 22].copy_from_slice(&240u16.to_le_bytes());
    let opt_off = pe_off + 24;
    exe[opt_off..opt_off + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    exe[opt_off + 108..opt_off + 112].copy_from_slice(&16u32.to_le_bytes());
    let rsrc_dd_off = opt_off + 112 + 2 * 8;
    exe[rsrc_dd_off..rsrc_dd_off + 4].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[rsrc_dd_off + 4..rsrc_dd_off + 8].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    let sec_off = opt_off + 240;
    exe[sec_off..sec_off + 5].copy_from_slice(b".rsrc");
    exe[sec_off + 8..sec_off + 12].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 12..sec_off + 16].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[sec_off + 16..sec_off + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 20..sec_off + 24].copy_from_slice(&rsrc_file_off.to_le_bytes());
    exe[rsrc_file_off as usize..rsrc_file_off as usize + rsrc.len()].copy_from_slice(&rsrc);
    exe
}

#[test]
fn pe_icon_sorts_groups_falls_back_and_supports_dll_scr_mun() {
    let dir = TestDir::new("thumb_pe_groups");
    let png_bytes = |color: Rgba<u8>| {
        let mut buf = std::io::Cursor::new(Vec::new());
        RgbaImage::from_pixel(32, 32, color)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    };

    // Named entry "a_winner" placed physically last still beats "B_LATER" and numeric ID 1.
    let unsorted = build_pe_with_groups(&[
        (None, 1, 1, png_bytes(RED)),
        (Some("B_LATER"), 0, 2, png_bytes(RED)),
        (Some("a_winner"), 0, 3, png_bytes(BLUE)),
    ]);
    for ext in ["exe", "dll", "scr", "mun"] {
        let path = dir.file(&format!("lib.{ext}"));
        std::fs::write(&path, &unsorted).unwrap();
        let thumb = generate_thumbnail(&path, 32).unwrap();
        assert_close(thumb.get_pixel(16, 16), BLUE);
    }

    // Broken first-ranked group falls back to the next valid group.
    let fallback = build_pe_with_groups(&[
        (Some("A_BROKEN"), 0, 1, b"not an icon".to_vec()),
        (Some("B_VALID"), 0, 2, png_bytes(BLUE)),
    ]);
    let fallback_path = dir.file("fallback.dll");
    std::fs::write(&fallback_path, fallback).unwrap();
    let thumb = generate_thumbnail(&fallback_path, 32).unwrap();
    assert_close(thumb.get_pixel(16, 16), BLUE);
}

#[test]
fn desktop_thumbnail_resolves_desktop_entry_icon_and_ignores_actions() {
    let dir = TestDir::new("thumb_desktop");
    let icon_png = dir.file("app.png");
    RgbaImage::from_pixel(48, 48, RED).save(&icon_png).unwrap();

    let desktop = dir.file("app.desktop");
    std::fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nName=App\nIcon={}\n[Desktop Action Extra]\nIcon=/missing/action.png\n",
            icon_png.display()
        ),
    )
    .unwrap();
    let thumb = generate_thumbnail(&desktop, 32).unwrap();
    assert_eq!(thumb.dimensions(), (32, 32));
    assert_close(thumb.get_pixel(16, 16), RED);

    // Icon= outside [Desktop Entry] is ignored.
    let action_only = dir.file("action.desktop");
    std::fs::write(
        &action_only,
        format!(
            "[Desktop Entry]\nName=NoIcon\n[Desktop Action Extra]\nIcon={}\n",
            icon_png.display()
        ),
    )
    .unwrap();
    assert!(generate_thumbnail(&action_only, 32).is_err());

    // Recursive .desktop target is rejected.
    let recursive = dir.file("loop.desktop");
    std::fs::write(
        &recursive,
        format!("[Desktop Entry]\nIcon={}\n", recursive.display()),
    )
    .unwrap();
    assert!(generate_thumbnail(&recursive, 32).is_err());
}

// A downloaded SVG must not make the app read other files, or reach a network share on Windows,
// just because its folder was opened.
#[test]
fn svg_does_not_load_files_it_references() {
    let dir = TestDir::new("thumb_svg_external");
    let secret = dir.file("secret.png");
    RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255]))
        .save(&secret)
        .unwrap();
    let svg = dir.file("evil.svg");
    std::fs::write(
        &svg,
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#0000ff"/><image href="{}" width="8" height="8"/></svg>"##,
            secret.display()
        ),
    )
    .unwrap();

    let thumb = generate_thumbnail(&svg, 8).unwrap();
    assert_eq!(thumb.get_pixel(4, 4).0, [0, 0, 255, 255]);
}

#[test]
fn svg_embedded_images_are_drawn_only_within_the_decode_limits() {
    let dir = TestDir::new("thumb_svg_embedded");
    let svg_file = dir.file("embedded.svg");
    let thumbnail = |body: &str| {
        std::fs::write(
            &svg_file,
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{body}</svg>"#),
        )
        .unwrap();
        generate_thumbnail(&svg_file, 8)
    };
    let image = |mime: &str, data: &[u8]| {
        let encoded: String = data.iter().map(|b| format!("%{b:02X}")).collect();
        format!(r#"<image href="data:{mime},{encoded}" width="8" height="8"/>"#)
    };
    let png = |side: u32| {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::GrayImage::from_pixel(side, side, image::Luma([255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        image("image/png", &bytes.into_inner())
    };
    let rect = r##"<rect width="8" height="8" fill="#ffffff"/>"##;
    let nested = |rects: usize| {
        let body = rect.repeat(rects);
        let svg =
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{body}</svg>"#);
        image("image/svg+xml", svg.as_bytes())
    };
    let is_white = |body: &str| thumbnail(body).unwrap().get_pixel(4, 4).0 == [255; 4];

    assert!(is_white(&png(8)));
    assert!(is_white(&nested(1)));
    // Small files that would decode to more than 96 MiB of RGBA, or draw too many nodes.
    assert!(thumbnail(&png(5100)).is_err());
    assert!(thumbnail(&nested(10_001)).is_err());

    // The header says 1x1, but the first frame is 6000x6000.
    let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0".to_vec();
    gif.extend([6000u16.to_le_bytes(), 6000u16.to_le_bytes()].concat());
    gif.extend(b"\0\x02\x02\x44\x01\0\x3b");
    assert!(thumbnail(&image("image/gif", &gif)).is_err());

    // One 16 MB image, decoded again for each element that uses it.
    let shared = png(2000);
    let pattern = format!(
        r#"<pattern id="p" width="8" height="8" patternUnits="userSpaceOnUse">{shared}</pattern>"#
    );
    let mask = format!(r#"<mask id="m">{shared}</mask>"#);
    let filled = r#"<rect width="8" height="8" fill="url(#p)"/>"#;
    let masked = r##"<rect width="8" height="8" fill="#ffffff" mask="url(#m)"/>"##;
    for (definition, user) in [(&pattern, filled), (&mask, masked)] {
        assert!(is_white(&format!("{definition}{user}")));
        assert!(thumbnail(&format!("{definition}{}", user.repeat(7))).is_err());
    }
}

// resvg takes the size of its bitmaps from the file, and one that cannot be allocated aborts the
// whole app instead of failing the thumbnail.
#[test]
fn svg_that_needs_huge_bitmaps_is_rejected() {
    let dir = TestDir::new("thumb_svg_bitmaps");
    let svg_file = dir.file("bitmaps.svg");
    let thumbnail = |body: &str| {
        std::fs::write(
            &svg_file,
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{body}</svg>"#),
        )
        .unwrap();
        generate_thumbnail(&svg_file, 256)
    };
    let tile = |side: u32| {
        format!(
            r##"<pattern id="p" width="{side}" height="{side}" patternUnits="userSpaceOnUse"><rect width="{side}" height="{side}" fill="#ffffff"/></pattern><rect width="8" height="8" fill="url(#p)"/>"##
        )
    };
    let layers = |depth: usize| {
        format!(
            r##"{}<rect x="-99" y="-99" width="200" height="200" fill="#ffffff"/>{}"##,
            r#"<g opacity="0.9"><path d="M0 0h1v1z"/>"#.repeat(depth),
            "</g>".repeat(depth)
        )
    };

    assert_eq!(thumbnail(&tile(4)).unwrap().get_pixel(99, 99).0, [255; 4]);
    assert!(thumbnail(&tile(12_000)).is_err());
    assert!(thumbnail(&layers(3)).is_ok());
    assert!(thumbnail(&layers(60)).is_err());

    let filter = |side: u32, primitives: &str| {
        format!(
            r##"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="{side}" height="{side}">{primitives}</filter><g filter="url(#f)"><rect width="8" height="8"/></g>"##
        )
    };
    let flood = r##"<feFlood flood-color="#ffffff"/>"##;
    let merge = format!(
        "{flood}<feMerge>{}</feMerge>",
        "<feMergeNode/>".repeat(20_000)
    );
    assert!(thumbnail(&filter(8, flood)).is_ok());
    assert!(thumbnail(&filter(60_000, flood)).is_err());
    assert!(thumbnail(&filter(8, &merge)).is_err());
    // The second region is tiny, but its inputs still copy the layer, as large as the first.
    let copies = "<feColorMatrix in=\"SourceGraphic\"/>".repeat(2_000);
    let two_filters = format!(
        r##"<filter id="a" filterUnits="userSpaceOnUse" x="0" y="0" width="40" height="40">{flood}</filter><filter id="b" filterUnits="userSpaceOnUse" x="0" y="0" width="1" height="1">{copies}</filter><g filter="url(#a) url(#b)"><rect width="8" height="8"/></g>"##
    );
    assert!(thumbnail(&two_filters).is_err());
    let noise =
        |octaves: u32| format!(r#"<feTurbulence baseFrequency="0.1" numOctaves="{octaves}"/>"#);
    assert!(thumbnail(&filter(8, &noise(4))).is_ok());
    assert!(thumbnail(&filter(8, &noise(1_000_000))).is_err());

    let clips = |depth: usize| {
        let nested: String = (1..=depth)
            .map(|i| {
                format!(
                    r##"<clipPath id="c{i}"><path clip-path="url(#c{})" d="M0 0h8v8H0z"/></clipPath>"##,
                    i - 1
                )
            })
            .collect();
        format!(
            r##"<clipPath id="c0"><path d="M0 0h8v8H0z"/></clipPath>{nested}<rect width="8" height="8" clip-path="url(#c{depth})"/>"##
        )
    };
    assert!(thumbnail(&clips(2)).is_ok());
    assert!(thumbnail(&clips(300)).is_err());
}

#[test]
fn svg_that_copies_an_embedded_image_too_often_is_rejected_while_parsing() {
    let dir = TestDir::new("thumb_svg_uses");
    let svg_file = dir.file("uses.svg");
    let comment = "20".repeat(200_000).replace("20", "%20");
    let write = |uses: usize| {
        let nested = format!("%3Csvg xmlns='http://www.w3.org/2000/svg' width='1' height='1'%3E{comment}%3Crect width='1' height='1'/%3E%3C/svg%3E");
        std::fs::write(
            &svg_file,
            format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><defs><image id="i" width="8" height="8" href="data:image/svg+xml,{nested}"/></defs>{}</svg>"##,
                r##"<use href="#i"/>"##.repeat(uses)
            ),
        )
        .unwrap();
    };
    write(2);
    assert!(generate_thumbnail(&svg_file, 8).is_ok());
    write(300);
    let error = generate_thumbnail(&svg_file, 8).unwrap_err();
    assert_eq!(error.to_string(), "SVG embeds too much data");
}

#[test]
fn svg_that_expands_while_parsing_is_rejected() {
    use std::io::Write;
    let dir = TestDir::new("thumb_svg_expansion");
    let svg_file = dir.file("expansion.svg");
    let gzip = |data: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    };
    let thumbnail = |data: &[u8]| {
        std::fs::write(&svg_file, data).unwrap();
        generate_thumbnail(&svg_file, 8)
    };
    let padded = |spaces: usize| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{}<rect width="8" height="8"/></svg>"##,
            " ".repeat(spaces)
        )
    };
    assert!(thumbnail(&gzip(padded(10).as_bytes())).is_ok());
    let bomb = gzip(padded(5_000_000).as_bytes());
    assert!(thumbnail(&bomb).is_err());
    assert!(thumbnail(&gzip(&bomb)).is_err());

    // Old Illustrator exports declare their namespaces as entities.
    let entities = |length: usize, references: usize| {
        format!(
            r##"<!DOCTYPE svg [<!ENTITY a "{}">]><svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><desc>{}</desc><rect width="8" height="8"/></svg>"##,
            "x".repeat(length),
            "&a;".repeat(references)
        )
    };
    assert!(thumbnail(entities(30, 20).as_bytes()).is_ok());
    assert!(thumbnail(entities(1_000_000, 100_000).as_bytes()).is_err());
    let nested = entities(30, 1).replace("<!ENTITY a", "<!ENTITY b '&a;&a;'><!ENTITY a");
    assert!(thumbnail(nested.as_bytes()).is_err());
}
