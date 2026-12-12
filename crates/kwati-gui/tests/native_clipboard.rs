//! Exchanges files with another process through the real Windows or macOS clipboard (#132).
//!
//! It replaces whatever is on the clipboard, so it only runs with KWATI_NATIVE_CLIPBOARD_TEST=1.
//! It has no test harness because AppKit has to be used from the main thread.

fn main() {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    if std::env::var_os("KWATI_NATIVE_CLIPBOARD_TEST").is_some() {
        native::run();
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod native {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;

    use gpui::{App, Application, ClipboardItem};

    pub fn run() {
        // On Windows, gpui reports a failed start in a dialog that nobody can close in CI.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(120));
            eprintln!("native clipboard: timed out");
            std::process::exit(1);
        });
        Application::headless().run(|cx| {
            exchange_files(cx);
            println!("native clipboard: ok");
            std::process::exit(0);
        });
    }

    fn exchange_files(cx: &App) {
        let root = std::env::temp_dir().join(format!("kwati native {}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let files = ["a b.txt", "férias.txt"].map(|name| root.join(name));
        for file in &files {
            fs::write(file, "content").unwrap();
        }

        for is_cut in [false, true] {
            let item = ClipboardItem::new_external_paths(files.clone(), is_cut);
            cx.write_to_clipboard(item.clone());
            assert!(cx.clipboard_has_external_paths());
            assert_eq!(cx.read_from_clipboard(), Some(item));
            assert_eq!(canonical(&files_seen_by_the_system()), canonical(&files));
            #[cfg(target_os = "windows")]
            assert_eq!(drop_effect_seen_by_the_system(), if is_cut { 2 } else { 1 });
        }

        copy_with_the_system(&files[0]);
        assert!(cx.clipboard_has_external_paths());
        let item = cx.read_from_clipboard().unwrap();
        let paths = item.external_paths().unwrap();
        assert_eq!(canonical(paths), canonical(&files[..1]));
        assert!(!item.is_cut(), "another application's copy is not our cut");

        cx.write_to_clipboard(ClipboardItem::empty());
        assert!(!cx.clipboard_has_external_paths());
        let _ = fs::remove_dir_all(&root);
    }

    fn canonical(paths: &[PathBuf]) -> Vec<PathBuf> {
        paths
            .iter()
            .map(|path| fs::canonicalize(path).unwrap())
            .collect()
    }

    fn output(command: &mut Command) -> String {
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    #[cfg(target_os = "windows")]
    fn powershell(script: &str) -> String {
        let script = format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {script}");
        output(Command::new("powershell.exe").args(["-NoProfile", "-STA", "-Command", &script]))
    }

    #[cfg(target_os = "windows")]
    fn files_seen_by_the_system() -> Vec<PathBuf> {
        powershell("Get-Clipboard -Format FileDropList | ForEach-Object { $_.FullName }")
            .lines()
            .map(PathBuf::from)
            .collect()
    }

    #[cfg(target_os = "windows")]
    fn drop_effect_seen_by_the_system() -> u32 {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
             [System.Windows.Forms.Clipboard]::GetData('Preferred DropEffect').ReadByte()";
        powershell(script).trim().parse().unwrap()
    }

    #[cfg(target_os = "windows")]
    fn copy_with_the_system(file: &Path) {
        powershell(&format!("Set-Clipboard -Path '{}'", file.display()));
    }

    #[cfg(target_os = "macos")]
    fn files_seen_by_the_system() -> Vec<PathBuf> {
        let script = "ObjC.import('AppKit'); \
             ObjC.deepUnwrap($.NSPasteboard.generalPasteboard\
             .propertyListForType('NSFilenamesPboardType')).join('\\n')";
        output(Command::new("osascript").args(["-l", "JavaScript", "-e", script]))
            .lines()
            .map(PathBuf::from)
            .collect()
    }

    #[cfg(target_os = "macos")]
    fn copy_with_the_system(file: &Path) {
        let script = format!("set the clipboard to (POSIX file \"{}\")", file.display());
        output(Command::new("osascript").args(["-e", &script]));
    }
}
