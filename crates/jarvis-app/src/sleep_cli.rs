//! `jarvis --sleep`: разобрать журнал разговоров сейчас, включая
//! сегодняшний день («сон» вручную — проверить, что попадёт в память).
//! Только при остановленном Джарвисе: иначе он перезапишет память своей копией.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use anyhow::{Context as _, bail};
use jarvis_app::brain::local_now;
use jarvis_app::memory::{DayLog, Memory};
use jarvis_app::sleep::{self, SleepState};
use jarvis_app::spend::Ledger;
use jarvis_core::Config;

/// Больше разборов за один запуск — остальное в следующий раз.
const MAX_ROUNDS: usize = 20;

pub fn run(root: &Path, config: &Config) -> anyhow::Result<()> {
    if !config.memory.enabled {
        bail!("долгая память выключена ([memory] enabled = false)");
    }
    // Пока жив `_instance`, Джарвис не запустится и не затрёт результат.
    let Some(_instance) = jarvis_platform::acquire_single_instance(crate::daemon::INSTANCE_NAME)
        .context("не удалось проверить, запущен ли Джарвис")?
    else {
        bail!("Джарвис запущен — сначала остановите его: jarvis --stop");
    };
    let data_dir = crate::hearing::data_dir(root, config);
    let encrypt = config.memory.encrypt;
    let mut memory = Memory::open(&data_dir, encrypt, config.memory.max_facts)
        .context("долгая память не открылась")?;
    let log = DayLog::open(&data_dir, encrypt);
    let model = sleep::sleep_model(config).context("модель «сна» недоступна")?;
    let mut ledger = Ledger::open(&data_dir, local_now());
    let cancel = AtomicBool::new(false);
    println!(
        "«Сон»: модель {}, фактов в памяти {}.",
        config.memory.model,
        memory.facts().len()
    );
    let mut rounds = 0;
    while rounds < MAX_ROUNDS {
        let state = SleepState::load(&data_dir)?;
        let Some(task) = sleep::next_task(&log, &state, local_now().date(), true)? else {
            break;
        };
        rounds += 1;
        println!("\n{}: обмены {}–{}…", task.day, task.start + 1, task.end);
        let message = sleep::task_message(&task, &memory);
        let (dream, turn) = sleep::dream(model.as_ref(), &message, &cancel)?;
        let cost = ledger.record(local_now(), &turn.model, &turn.usage);
        let done = sleep::finish(
            &mut memory,
            &log,
            &data_dir,
            encrypt,
            &task,
            &dream,
            local_now(),
            config.memory.keep_days,
        )?;
        let s = &done.stats;
        println!(
            "  добавлено {}, обновлено {}, подтверждено {}, убрано {}, дневник: {}",
            s.added,
            s.updated,
            s.confirmed,
            s.archived,
            if s.diary { "да" } else { "нет" }
        );
        for why in &s.skipped {
            println!("  пропущено: {why}");
        }
        if done.removed_days > 0 {
            println!("  удалено старых журналов: {}", done.removed_days);
        }
        println!(
            "  токены: вход {}, выход {}{}",
            cost.usage.total_input(),
            cost.usage.output,
            cost.usd
                .map(|usd| format!(" · ${usd:.4}"))
                .unwrap_or_default()
        );
    }
    if rounds == 0 {
        println!("Разбирать нечего: весь журнал уже разобран.");
    }
    println!("\nВ памяти ({} фактов):", memory.facts().len());
    let listing = memory.listing();
    if !listing.is_empty() {
        println!("{listing}");
    }
    Ok(())
}
