use std::path::Path;
use std::process::Command;
use std::{env, fs};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=KWATI_COMMIT");
    println!("cargo:rerun-if-env-changed=KWATI_DISTRIBUTION");

    let commit = env::var("KWATI_COMMIT")
        .ok()
        .filter(|commit| !commit.is_empty())
        .or_else(|| {
            // Following the commit in dev builds would rebuild the crate after every one.
            if env::var("PROFILE").as_deref() != Ok("release") {
                return Some("dev".into());
            }
            let head_log = git(&["rev-parse", "--git-path", "logs/HEAD"])?;
            if fs::exists(&head_log).unwrap_or(false) {
                println!("cargo:rerun-if-changed={}", Path::new(&head_log).display());
            }
            git(&["rev-parse", "HEAD"])
        })
        .unwrap_or_else(|| "unknown commit".into());
    let commit = commit
        .get(..12)
        .filter(|_| commit.len() == 40)
        .unwrap_or(&commit);
    println!("cargo:rustc-env=KWATI_COMMIT={commit}");
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    (output.status.success() && !text.trim().is_empty()).then(|| text.trim().to_string())
}
