//! `jarvis --ask "вопрос"`: спросить нейросеть текстом и услышать ответ —
//! тот же «мозг», нарезка на предложения и очередь озвучки, что у демона,
//! без микрофона. Печатает ответ по мере прихода и замеры задержек.
//! Команды, которые попросит нейросеть, только называются — не выполняются.
//! Долгая память только читается: факты уходят в подсказку, просьбы
//! «запомни / забудь» называются, но не выполняются; журнал дня не пишется.
//!
//! Для проверки без настоящего сервера адрес API можно подменить переменной
//! окружения `JARVIS_LLM_URL` (локальный поддельный сервер в тестах).

use std::io::Write as _;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use jarvis_app::answer::SpeechQueue;
use jarvis_app::brain::{
    Brain, BrainEvent, BrainOptions, ModelFactory, ModelTarget, tool_commands,
};
use jarvis_app::memory::{DayLog, Memory};
use jarvis_audio::pack::VoicePack;
use jarvis_audio::player::Player;
use jarvis_audio::tts::{PiperTts, SynthParams, TextToSpeech};
use jarvis_core::Config;
use jarvis_core::commands::Registry;
use jarvis_core::config::resolve;
use jarvis_llm::LlmError;
use jarvis_llm::tools::MemoryOp;

/// `model` — другая модель вместо `[llm] model` (`--model`): Claude или
/// модель из каталога.
pub fn run(
    root: &Path,
    config: &Config,
    question: &str,
    model: Option<&str>,
) -> anyhow::Result<()> {
    let llm = &config.llm;
    let settings = match model {
        Some(model) => jarvis_app::brain::settings_for(llm, model),
        None => jarvis_app::brain::claude_settings(llm),
    };
    let mut target = ModelTarget::new(config, settings)
        .map_err(|e| anyhow::anyhow!(jarvis_core::error_chain(&e)))?;
    let fake_server = std::env::var("JARVIS_LLM_URL").ok();
    if let Some(url) = &fake_server {
        target = target.with_url(url.clone());
    }
    eprintln!("Модель: {} ({})", target.model(), target.url());
    let factory: ModelFactory = Box::new(move || {
        let key = match &fake_server {
            // Поддельный сервер в тестах — настоящий ключ ему не нужен.
            Some(_) => "sk-ant-local-test".to_owned(),
            None => jarvis_llm::secrets::api_key()?.ok_or(LlmError::NoKey)?,
        };
        target.connect(key)
    });
    let registry = Registry::load(&resolve(root, &config.paths.commands));

    // Голос: без него — только текст.
    let tts = config
        .voice
        .tts_voice()
        .and_then(|name| jarvis_audio::models::tts_voice(root, config, name).ok())
        .and_then(|model| {
            PiperTts::new(
                &model,
                SynthParams::from_config(&config.voice),
                jarvis_audio::stress::from_config(&config.voice),
            )
            .ok()
        });
    let pack = VoicePack::load(&resolve(root, &config.paths.sounds).join(&config.voice.pack))
        .context("звуковой пакет не загружен")?;
    let mut player = Player::new(&pack, config.voice.volume).context("вывод звука не открылся")?;

    let data_dir = crate::hearing::data_dir(root, config);
    let memory = config
        .memory
        .enabled
        .then(|| {
            Memory::open(&data_dir, config.memory.encrypt, config.memory.max_facts)
                .inspect_err(|e| {
                    eprintln!(
                        "Долгая память не открылась: {}",
                        jarvis_core::error_chain(e)
                    )
                })
                .ok()
        })
        .flatten();
    let (tx, rx) = mpsc::channel();
    let brain = Brain::spawn(
        factory,
        tool_commands(&registry),
        BrainOptions {
            conversation: Duration::from_secs(60),
            ledger: Some(
                jarvis_app::spend::Ledger::open(&data_dir, jarvis_app::brain::local_now())
                    .priced_by(config),
            ),
            daily_limit_usd: jarvis_app::spend::daily_limit_usd(
                config.llm.daily_limit,
                config.llm.rub_per_usd,
            ),
            day_log: DayLog::disabled(),
            memory_tool: memory.is_some(),
            lookups: jarvis_app::lookup::from_config(
                config,
                Some(&data_dir),
                &registry
                    .note_files()
                    .into_iter()
                    .map(|(path, _)| path)
                    .collect::<Vec<_>>(),
                false,
            ),
            planner_tool: false,
            character: jarvis_app::character::describe(&config.character),
        },
        Box::new(move |e| {
            let _ = tx.send(e);
        }),
    )?;
    if let Some(memory) = &memory {
        println!("Фактов в долгой памяти: {}", memory.facts().len());
        brain.set_memory(memory.prompt_block_with_notes(&registry.note_files()));
    }
    println!("Вопрос: {question}");
    print!("Ответ: ");
    let _ = std::io::stdout().flush();
    let asked = Instant::now();
    let context = jarvis_app::brain::question_context(jarvis_app::brain::local_now(), None);
    brain.ask(1, question.to_owned(), Some(context));

    let mut queue: SpeechQueue<jarvis_audio::wav::Clip> = SpeechQueue::default();
    let mut printed = 0;
    let mut next_id = 0;
    let mut first_text = None;
    let mut first_audio = None;
    let mut done = false;
    let mut failed = None;
    let mut spent: Option<(jarvis_app::spend::AnswerCost, jarvis_app::spend::Spend)> = None;
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(BrainEvent::Text { text, .. }) => {
                first_text.get_or_insert_with(|| asked.elapsed());
                print!("{}", &text[printed..]);
                let _ = std::io::stdout().flush();
                printed = text.len();
            }
            Ok(BrainEvent::Sentence { text, .. }) => {
                if let Some(tts) = &tts {
                    next_id += 1;
                    queue.expect(next_id);
                    match tts.synthesize(&text) {
                        Ok(clip) => {
                            queue.ready(next_id, clip);
                        }
                        Err(e) => {
                            queue.failed(next_id);
                            tracing::warn!(error = %jarvis_core::error_chain(&e), "предложение не озвучено");
                        }
                    }
                }
            }
            Ok(BrainEvent::Done {
                commands, memory, ..
            }) => {
                for m in memory {
                    let what = match m.op {
                        MemoryOp::Remember { text, .. } => format!("запомнить «{text}»"),
                        MemoryOp::Forget { ids } => format!("забыть {ids:?}"),
                        MemoryOp::ForgetAll => "забыть всё".to_owned(),
                    };
                    print!("\n[нейросеть просит {what} — в режиме --ask не выполняется]");
                }
                for c in commands {
                    print!(
                        "\n[нейросеть просит команду {}{} — в режиме --ask не выполняется]",
                        c.command,
                        c.value.map(|v| format!(" = {v}")).unwrap_or_default()
                    );
                }
                done = true;
            }
            Ok(BrainEvent::Failed { failure, .. }) => {
                failed = Some(failure);
                done = true;
            }
            Ok(BrainEvent::Looking { what, .. }) => {
                print!("[справка: {what}…] ");
                let _ = std::io::stdout().flush();
            }
            Ok(BrainEvent::Looked { record, .. }) => {
                if let Some(error) = &record.error {
                    print!("[справка не получена: {error}] ");
                } else {
                    print!("[справка за {} мс] ", record.ms);
                }
                let _ = std::io::stdout().flush();
            }
            Ok(BrainEvent::Spent {
                answer: Some(cost),
                today,
            }) => {
                // Ответ после справки — несколько запросов: цена — их сумма.
                let cost = match spent.take() {
                    Some((mut total, _)) => {
                        total.usage.add(&cost.usage);
                        total.usd = total.usd.zip(cost.usd).map(|(a, b)| a + b);
                        total.model = cost.model;
                        total
                    }
                    None => cost,
                };
                spent = Some((cost, today));
            }
            Ok(BrainEvent::Spent { answer: None, .. }) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => done = true,
        }
        let now = Instant::now();
        if let Some(clip) = queue.next(now) {
            let duration = player.play_clip(&clip)?;
            queue.playing(now, duration);
            first_audio.get_or_insert_with(|| asked.elapsed());
        }
        if done && queue.idle(now) {
            break;
        }
    }
    println!();
    if let Some((cost, today)) = &spent {
        println!(
            "{}",
            jarvis_app::spend::answer_text(cost, today, config.llm.rub_per_usd)
        );
    }
    if let Some(failure) = failed {
        if failure == jarvis_app::brain::Failure::Limit {
            anyhow::bail!(
                "дневной лимит расхода исчерпан ([llm] daily_limit) — вопрос не отправлен"
            );
        }
        anyhow::bail!("нейросеть не ответила: {failure:?}");
    }
    let ms = |d: Option<Duration>| d.map_or("—".into(), |d| format!("{} мс", d.as_millis()));
    println!(
        "Первый текст через {}, первый звук через {}, всего {:.1} с.",
        ms(first_text),
        ms(first_audio),
        asked.elapsed().as_secs_f32()
    );
    Ok(())
}
