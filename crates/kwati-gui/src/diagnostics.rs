//! What a bug report needs besides the description: the build, the system, and the recent log.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::{env, fs, io};

use gpui::{App, Window};
use kwati_core::{format_size, ConnectionProfile};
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

/// The system and the end of the log at `log_path`, without the names in `profiles`.
pub fn report(log_path: Option<&Path>, profiles: &[ConnectionProfile]) -> String {
    let log = log_path.map(recent_log).unwrap_or_default();
    format!(
        "Kwatí: {}\n{}\n\n{}",
        version(),
        system_info(),
        redact(&log, dirs::home_dir().as_deref(), profiles)
    )
}

/// Writes [`report`] beside the log, where the user can read it before sending it.
pub fn save_report(log_path: &Path, profiles: &[ConnectionProfile]) -> io::Result<SavedReport> {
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
        report(Some(log_path), profiles).as_bytes(),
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

fn redact(text: &str, home: Option<&Path>, profiles: &[ConnectionProfile]) -> String {
    let mut text = text.to_string();
    if let Some(home) = home.filter(|home| home.parent().is_some()) {
        text = replace_word(&text, &home.to_string_lossy(), "~");
        if let Some(user) = home.file_name() {
            text = replace_word(&text, &user.to_string_lossy(), "<user>");
        }
    }
    for (ix, profile) in profiles.iter().enumerate() {
        let server = format!("<server {}>", ix + 1);
        text = replace_word(&text, &profile.host, &server);
        text = replace_word(&text, &profile.name, &server);
        text = replace_word(&text, &profile.user, "<user>");
    }
    text
}

/// Replaces `word` in any ASCII case, but not inside a longer word.
fn replace_word(text: &str, word: &str, with: &str) -> String {
    let word = word.to_ascii_lowercase();
    if word.is_empty() {
        return text.to_string();
    }
    let lower = text.to_ascii_lowercase();
    let mut replaced = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, _) in lower.match_indices(&word) {
        let end = start + word.len();
        let inside_word = lower[..start].ends_with(char::is_alphanumeric)
            || lower[end..].starts_with(char::is_alphanumeric);
        if !inside_word {
            replaced.push_str(&text[copied..start]);
            replaced.push_str(with);
            copied = end;
        }
    }
    replaced.push_str(&text[copied..]);
    replaced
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
    use kwati_core::{AuthMethod, Protocol};

    fn profile(name: &str, host: &str, user: &str) -> ConnectionProfile {
        ConnectionProfile {
            id: "id".into(),
            name: name.into(),
            protocol: Protocol::Sftp,
            host: host.into(),
            port: 22,
            user: user.into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        }
    }

    #[test]
    fn report_hides_who_and_where_but_keeps_what_failed() {
        let log = "Cannot open /home/maria/Fotos: denied\n\
                   Cannot connect to Trabalho: NAS.example.org:22 refused bob\n\
                   mounted /run/media/maria/disk, bobsled 10.0.0.12\n";
        let profiles = [
            profile("Trabalho", "nas.example.org", "bob"),
            profile("Casa", "10.0.0.1", ""),
        ];

        let text = redact(log, Some(Path::new("/home/maria")), &profiles);

        assert_eq!(
            text,
            "Cannot open ~/Fotos: denied\n\
             Cannot connect to <server 1>: <server 1>:22 refused <user>\n\
             mounted /run/media/<user>/disk, bobsled 10.0.0.12\n"
        );
    }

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
