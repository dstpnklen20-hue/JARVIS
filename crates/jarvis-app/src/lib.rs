//! Логика приложения, которую удобно проверять тестами отдельно от
//! бинарника `jarvis` (трей, потоки и ввод-вывод — в `main.rs` и модулях бинарника).

pub mod answer;
pub mod brain;
pub mod character;
pub mod claude_task;
pub mod day_context;
pub mod initiative;
pub mod lookup;
pub mod memory;
pub mod mic_watch;
pub mod notify;
pub mod phrasing;
pub mod resolver;
pub mod selfcheck;
pub mod simulate;
pub mod sleep;
pub mod speech;
pub mod spend;
pub mod system;
pub mod task_panel;
pub mod taste;
pub mod timer;

/// Короткий хеш коммита сборки (как на GitHub); «+» — были незакоммиченные
/// изменения; пусто — собрано без git (см. `build.rs`).
pub const COMMIT: &str = env!("JARVIS_COMMIT");

/// Версия по номеру выкладки на GitHub (ваша схема, 2026-10-22): первые
/// две цифры — номер глобального обновления (десятки и единицы), третья —
/// мини-изменения в нём. 13-е глобальное и 7-е мини — «v1.3.7».
/// Номер ставится в `Cargo.toml` перед каждой выкладкой.
pub fn version() -> String {
    format!("v{}", env!("CARGO_PKG_VERSION"))
}

/// Версия с коммитом сборки — для лога, `jarvis --check` и подсказки в окне.
pub fn version_full() -> String {
    with_commit(&version(), COMMIT)
}

fn with_commit(version: &str, commit: &str) -> String {
    if commit.is_empty() {
        version.to_owned()
    } else {
        format!("{version} ({commit})")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_release_number_with_commit_aside() {
        assert_eq!(super::with_commit("v0.4.0", "1a2b3c4"), "v0.4.0 (1a2b3c4)");
        assert_eq!(super::with_commit("v0.4.0", ""), "v0.4.0");
        let v = super::version();
        let parts: Vec<&str> = v.trim_start_matches('v').split('.').collect();
        assert_eq!(parts.len(), 3, "{v}");
        assert!(parts.iter().all(|p| p.parse::<u32>().is_ok()), "{v}");
    }
}
