//! What a bug report needs besides the description: the build, the system, and the recent log.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{env, fs, io};

use gpui::{App, Window};
use kwati_core::format_size;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use crate::logging::{self, private_file_options};

const NEW_ISSUE_URL: &str = "https://github.com/BGLuis/kwati/issues/new?template=bug_report.yml";
const MAX_REPORT_LINES: usize = 2000;

static DISPLAY: OnceLock<String> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReport {
    pub path: PathBuf,
    /// Opens the bug form with the version and the system filled in.
    pub issue_url: String,
}

pub fn version() -> String {
    format!(
        "{} ({}, {})",
        env!("CARGO_PKG_VERSION"),
        env!("KWATI_COMMIT"),
        option_env!("KWATI_DISTRIBUTION").unwrap_or("built from source")
    )
}

/// Keeps and logs what only an open window knows: the display server and the GPU.
pub fn record_display(window: &Window, cx: &App) {
    let gpu = window.gpu_specs().map_or("unknown".into(), |gpu| {
        let emulated = if gpu.is_software_emulated {
            " (software)"
        } else {
            ""
        };
        format!(
            "{}{emulated}, {} {}",
            gpu.device_name, gpu.driver_name, gpu.driver_info
        )
    });
    let mut display = format!("GPU: {gpu}\nScale: {}", window.scale_factor());
    if !cx.compositor_name().is_empty() {
        display.push_str(&format!("\nDisplay server: {}", cx.compositor_name()));
    }
    log::info!("{}", display.replace('\n', "; "));
    let _ = DISPLAY.set(display);
}

/// One `name: value` a line. Reads files of the system, so it stays off the UI thread.
pub fn system_info() -> String {
    let memory = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram()),
    )
    .ok()
    .map(|system| system.total_memory());
    let mut info = format!(
        "OS: {}\nKernel: {}\nArchitecture: {}\nMemory: {}",
        System::long_os_version().unwrap_or_else(|_| env::consts::OS.into()),
        System::kernel_version().unwrap_or_else(|_| "unknown".into()),
        env::consts::ARCH,
        format_size(memory),
    );
    for (label, variable) in [
        ("Desktop", "XDG_CURRENT_DESKTOP"),
        ("Session", "XDG_SESSION_TYPE"),
    ] {
        if let Ok(value) = env::var(variable) {
            info.push_str(&format!("\n{label}: {value}"));
        }
    }
    if let Some(display) = DISPLAY.get() {
        info.push_str(&format!("\n{display}"));
    }
    info
}

/// The system and the end of the log at `log_path`, which holds no name given to
/// [`logging::hide`].
pub fn report(log_path: Option<&Path>) -> String {
    let log = log_path.map(recent_log).unwrap_or_default();
    format!("Kwatí: {}\n{}\n\n{}", version(), system_info(), log)
}

/// Writes [`report`] beside the log, where the user can read it before sending it.
pub fn save_report(log_path: &Path) -> io::Result<SavedReport> {
    log::logger().flush();
    let path = log_path.with_file_name("kwati-report.txt");
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    io::Write::write_all(
        &mut private_file_options()
            .write(true)
            .truncate(true)
            .open(&path)?,
        report(Some(log_path)).as_bytes(),
    )?;
    let issue_url = format!(
        "{NEW_ISSUE_URL}&version={}&environment={}",
        percent_encode(&version()),
        percent_encode(&system_info())
    );
    Ok(SavedReport { path, issue_url })
}

fn recent_log(path: &Path) -> String {
    let mut text = String::new();
    for path in [logging::rotated_path(path), path.to_path_buf()] {
        text.push_str(&String::from_utf8_lossy(
            &fs::read(path).unwrap_or_default(),
        ));
    }
    let skipped = text.lines().count().saturating_sub(MAX_REPORT_LINES);
    text.split_inclusive('\n').skip(skipped).collect()
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_joins_the_rotated_log_and_keeps_its_end() {
        let dir = env::temp_dir().join(format!("kwati_test_report_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kwati.log");
        let old: String = (0..MAX_REPORT_LINES)
            .map(|n| format!("old {n}\n"))
            .collect();
        fs::write(logging::rotated_path(&path), old).unwrap();
        fs::write(&path, "new 0\nnew 1\n").unwrap();

        let log = recent_log(&path);

        assert_eq!(log.lines().count(), MAX_REPORT_LINES);
        assert!(log.starts_with("old 2\n"), "{}", &log[..20]);
        assert!(log.ends_with("new 0\nnew 1\n"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn issue_fields_survive_the_url() {
        assert_eq!(
            percent_encode("OS: Arch & Kwatí\n"),
            "OS%3A%20Arch%20%26%20Kwat%C3%AD%0A"
        );
    }
}
