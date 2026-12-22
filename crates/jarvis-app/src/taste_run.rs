//! `jarvis --taste [--models a,b,c]`: «дегустация» моделей — вопросы из
//! `tools/taste/questions.toml` каждой модели, итог — страница для оценки в
//! `data/taste/<время>/index.html` и данные `results.json`. Расход пишется в
//! общий журнал (идёт в итог дня), дневной лимит не проверяется — запуск ручной.

use std::path::Path;

use anyhow::Context as _;
use jarvis_app::brain::{
    ModelTarget, local_now, question_context, settings_for, system_prompt, today, tool_commands,
    tool_list,
};
use jarvis_app::spend::{Ledger, money};
use jarvis_app::taste::{self, Cell, Setup};
use jarvis_core::Config;
use jarvis_core::commands::Registry;
use jarvis_core::config::resolve;

pub fn run(
    root: &Path,
    config: &Config,
    models: &[String],
    questions: Option<&Path>,
    sequential: bool,
) -> anyhow::Result<()> {
    let file = match questions {
        Some(file) => resolve(root, file),
        None => root.join(taste::QUESTIONS_FILE),
    };
    let questions = taste::load_questions(&file)
        .with_context(|| format!("вопросы дегустации не прочитаны: {}", file.display()))?;
    let models: Vec<String> = if models.is_empty() {
        taste::DEFAULT_MODELS
            .iter()
            .map(|m| (*m).to_owned())
            .collect()
    } else {
        models
            .iter()
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
            .collect()
    };
    // Повтор в списке — лишние деньги и путаница на странице.
    let mut models_unique: Vec<String> = Vec::new();
    for m in models {
        if !models_unique.contains(&m) {
            models_unique.push(m);
        }
    }
    let models = models_unique;
    let key = jarvis_llm::secrets::api_key()
        .map_err(|e| anyhow::anyhow!(jarvis_core::error_chain(&e)))?
        .context("ключ API не сохранён (jarvis --set-api-key)")?;

    let registry = Registry::load(&resolve(root, &config.paths.commands));
    let setup = Setup {
        // Без долгой памяти: факты личные и не уходят разным компаниям.
        system: system_prompt(
            &today(),
            &jarvis_app::character::describe(&config.character),
            None,
            None,
            None,
        ),
        tools: tool_list(
            &tool_commands(&registry),
            config.memory.enabled,
            false,
            None,
        ),
        context: question_context(local_now(), None),
    };
    let clients: Vec<taste::Contestant> = models
        .iter()
        .map(|id| {
            let mut settings = settings_for(&config.llm, id);
            // Отказ модели — тоже ответ для сравнения: без запасной модели.
            settings.fallback = false;
            let client = ModelTarget::new(config, settings).and_then(|t| t.connect(key.clone()));
            (id.clone(), client)
        })
        .collect();

    let total = questions.len() * models.len();
    eprintln!(
        "Дегустация: {} вопросов × {} моделей = {total} запросов (платно, доли цента каждый)…",
        questions.len(),
        models.len()
    );
    // Цена — по журналу расхода (каталог посредника и поправка для Claude);
    // пишется сразу после ответа, чтобы прерванный запуск не потерял расход.
    let data_dir = crate::hearing::data_dir(root, config);
    let ledger = std::sync::Mutex::new(Ledger::open(&data_dir, local_now()).priced_by(config));
    let done = std::sync::atomic::AtomicUsize::new(0);
    let cells = taste::run_all(
        clients,
        &setup,
        &questions,
        sequential,
        &|cell: &mut Cell| {
            if cell.error.is_none()
                && let Ok(mut ledger) = ledger.lock()
            {
                cell.usd = ledger.record(local_now(), &cell.model, &cell.usage).usd;
            }
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            let mark = if cell.error.is_some() {
                "ошибка"
            } else {
                "ок"
            };
            eprintln!(
                "  [{n}/{total}] {} · {} — {mark}",
                cell.model, cell.question
            );
        },
    );

    let now = local_now();
    let stamp = format!(
        "{:04}-{:02}-{:02}_{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    // Прошлый запуск не затирается: занятое имя получает номер.
    let base = data_dir.join("taste");
    let mut dir = base.join(&stamp);
    let mut n = 2;
    while dir.exists() {
        dir = base.join(format!("{stamp}_{n}"));
        n += 1;
    }
    std::fs::create_dir_all(&dir).with_context(|| format!("не создана папка {}", dir.display()))?;
    let title = format!(
        "Дегустация моделей — {}",
        jarvis_app::brain::russian_date_of(now.date())
    );
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64);
    let letters = taste::blind_letters(&models, seed);
    let results = serde_json::json!({
        "questions": questions,
        "cells": cells,
        "summary": taste::summarize(&cells),
        "letters": letters,
    });
    std::fs::write(
        dir.join("results.json"),
        serde_json::to_string_pretty(&results)?,
    )
    .context("results.json не записан")?;
    let page = dir.join("index.html");
    std::fs::write(
        &page,
        taste::render_page(&title, &questions, &cells, &letters),
    )
    .context("страница не записана")?;

    println!(
        "\n{:<22} {:>9} {:>8} {:>10} {:>7}",
        "модель", "проверки", "текст", "цена", "ошибки"
    );
    let rub = config.llm.rub_per_usd;
    for s in taste::summarize(&cells) {
        println!(
            "{:<22} {:>4}/{:<4} {:>8} {:>10} {:>7}",
            s.model,
            s.checks_ok,
            s.checks_all,
            s.median_first_ms
                .map_or("—".into(), |ms| format!("{:.1} с", ms as f64 / 1000.0)),
            money(s.usd, rub),
            s.errors
        );
    }
    let spent: f64 = cells.iter().filter_map(|c| c.usd).sum();
    println!("\nВсего потрачено: {}", money(spent, rub));
    println!("Страница для оценки: {}", page.display());
    Ok(())
}
