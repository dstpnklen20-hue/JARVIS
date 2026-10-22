//! Логика приложения, которую удобно проверять тестами отдельно от
//! бинарника `jarvis` (трей, потоки и ввод-вывод — в `main.rs` и модулях бинарника).

pub mod answer;
pub mod brain;
pub mod claude_task;
pub mod notify;
pub mod resolver;
pub mod simulate;
pub mod speech;
pub mod system;
pub mod task_panel;
pub mod timer;

/// Короткий хеш коммита сборки (как на GitHub); «+» — были незакоммиченные
/// изменения; пусто — собрано без git (см. `build.rs`).
pub const COMMIT: &str = env!("JARVIS_COMMIT");

/// «v0.1.0 · 1a2b3c4» — версия для окна, лога и `jarvis --check`.
pub fn version() -> String {
    version_label(env!("CARGO_PKG_VERSION"), COMMIT)
}

fn version_label(version: &str, commit: &str) -> String {
    if commit.is_empty() {
        format!("v{version}")
    } else {
        format!("v{version} · {commit}")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_shows_commit_when_known() {
        assert_eq!(super::version_label("0.1.0", "1a2b3c4"), "v0.1.0 · 1a2b3c4");
        assert_eq!(super::version_label("0.1.0", ""), "v0.1.0");
        assert!(super::version().starts_with('v'));
    }
}
