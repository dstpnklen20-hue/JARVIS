//! Номер коммита в версии Джарвиса (2026-10-22, ваша просьба: версия в окне
//! — как у коммита на GitHub). `JARVIS_COMMIT` — короткий хеш HEAD; есть
//! незакоммиченные изменения — с пометкой «+»; git нет — пусто.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    Some(text.trim().to_owned())
}

fn main() {
    let commit = git(&["rev-parse", "--short=7", "HEAD"]).unwrap_or_default();
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let version = match (commit.is_empty(), dirty) {
        (true, _) => String::new(),
        (false, false) => commit,
        (false, true) => format!("{commit}+"),
    };
    println!("cargo:rustc-env=JARVIS_COMMIT={version}");

    // Пересобрать при новом коммите и при изменении индекса (git add / commit).
    if let Some(git_dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        let dir = Path::new(&git_dir);
        for file in ["HEAD", "index", "packed-refs"] {
            println!("cargo:rerun-if-changed={}", dir.join(file).display());
        }
        if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
            println!("cargo:rerun-if-changed={}", dir.join(head).display());
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
}
