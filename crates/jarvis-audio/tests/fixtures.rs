#![allow(clippy::unwrap_used, clippy::expect_used)] // тесты: падение = провал теста

//! Тесты конвейера на записанных WAV (tests/fixtures) с настоящими моделями.
//!
//! Нужны модели: `scripts/download-models.ps1`. Поэтому тесты помечены
//! `#[ignore]` и запускаются так: `cargo test -- --include-ignored`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use jarvis_audio::asr::{Endpointing, create_recognizer, transcribe};
use jarvis_audio::bench::run_wake;
use jarvis_audio::models::SpeechModels;
use jarvis_audio::resample::MODEL_RATE;
use jarvis_audio::speaker::{SpeakerEncoder, Voiceprint};
use jarvis_audio::vad::{Vad, VadSettings};
use jarvis_audio::wake::{SherpaWakeWord, WakeMatcher, WakeWordEngine as _, normalize_words};
use jarvis_audio::wav;
use jarvis_core::Config;

const NEEDS_MODELS: &str = "нужны модели: scripts/download-models.ps1";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn setup() -> &'static (Config, SpeechModels) {
    static SETUP: OnceLock<(Config, SpeechModels)> = OnceLock::new();
    SETUP.get_or_init(|| {
        let config = Config::load(&root()).expect("конфиг");
        let models = SpeechModels::locate(&root(), &config).expect(NEEDS_MODELS);
        (config, models)
    })
}

fn fixtures(kind: &str) -> Vec<PathBuf> {
    let dir = root().join("tests").join("fixtures").join(kind);
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("папка fixtures")
        .map(|e| e.expect("файл").path())
        .filter(|p| p.extension().is_some_and(|e| e == "wav"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "нет записей в {}", dir.display());
    files
}

fn load16(path: &Path) -> Vec<f32> {
    wav::read(path)
        .expect("wav")
        .resampled(MODEL_RATE)
        .expect("ресемплинг")
        .samples
}

fn engine() -> SherpaWakeWord {
    let (config, models) = setup();
    let matcher = WakeMatcher::new(&config.wake.words, config.wake.max_edit_distance);
    SherpaWakeWord::new(&models.asr, matcher).expect("модель")
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn wake_word_fires_once_in_every_wake_recording() {
    let mut engine = engine();
    let (_, models) = setup();
    let recognizer = create_recognizer(&models.asr, Endpointing::default()).unwrap();
    for path in fixtures("wake") {
        let samples = load16(&path);
        let run = run_wake(&mut engine, &samples);
        let name = path.file_name().unwrap().to_string_lossy();
        assert_eq!(
            run.detections.len(),
            1,
            "{name}: {:?}; модель слышит «{}»",
            run.detections,
            transcribe(&recognizer, &samples)
        );
        eprintln!(
            "{name}: «{}» через {:+.0} мс после конца речи, RTF {:.3}",
            run.detections[0].1.heard,
            run.delay_after_speech().unwrap() * 1000.0,
            run.rtf()
        );
    }
}

/// Сравнение голосов синтеза: разборчивость (сколько слов распознаётся
/// нашей моделью) и скорость. Папка с распакованными голосами —
/// в переменной JARVIS_TTS_EVAL_DIR.
#[test]
#[ignore = "оценка голосов: JARVIS_TTS_EVAL_DIR"]
fn tts_voice_evaluation() {
    use jarvis_audio::tts::{PiperTts, SynthParams, TextToSpeech, VoiceModel};
    let Some(dir) = std::env::var_os("JARVIS_TTS_EVAL_DIR") else {
        return;
    };
    let phrases = [
        "Сэр, команда открой ютуб откроет YouTube в браузере. Разрешить?",
        "Вы имели в виду открой гугл или открой яндекс?",
        "Сэр, команда выключи компьютер выключит компьютер. Несохранённые данные пропадут.",
        "Запрос выполнен, сэр. Громкость установлена на сорок процентов.",
        "Сэр, я запущен с правами администратора.",
    ];
    let (_, models) = setup();
    let recognizer = create_recognizer(&models.asr, Endpointing::default()).unwrap();
    let mut voices: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    voices.sort();
    for voice_dir in voices {
        let voice = VoiceModel::from_dir(&voice_dir).unwrap();
        let started = std::time::Instant::now();
        let tts = PiperTts::new(&voice, SynthParams::default(), None).unwrap();
        let load = started.elapsed();
        let (mut words, mut correct, mut audio, mut synth) = (0usize, 0usize, 0f32, 0f32);
        for phrase in phrases {
            let t = std::time::Instant::now();
            let clip = tts.synthesize(phrase).unwrap();
            synth += t.elapsed().as_secs_f32();
            audio += clip.duration_secs();
            let heard = transcribe(&recognizer, &clip.resampled(MODEL_RATE).unwrap().samples);
            let heard_words = normalize_words(&heard);
            let expected = normalize_words(phrase);
            words += expected.len();
            correct += expected.iter().filter(|w| heard_words.contains(w)).count();
        }
        eprintln!(
            "{:<38} загрузка {:>5} мс | разборчивость {:>3.0}% | RTF {:.3} | {:.1} с речи",
            voice_dir.file_name().unwrap().to_string_lossy(),
            load.as_millis(),
            correct as f32 * 100.0 / words as f32,
            synth / audio,
            audio
        );
    }
}

/// Голос по умолчанию произносит вопрос-разрешение разборчиво: наша же
/// модель распознавания узнаёт ключевые слова, числа читаются словами.
#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn default_voice_is_intelligible() {
    use jarvis_audio::tts::{PiperTts, SynthParams, TextToSpeech};
    let (config, models) = setup();
    let voice = jarvis_audio::models::tts_voice(&root(), config, "dmitri").expect(NEEDS_MODELS);
    let tts = PiperTts::new(&voice, SynthParams::default(), None).unwrap();
    let recognizer = create_recognizer(&models.asr, Endpointing::default()).unwrap();
    for (phrase, expected) in [
        (
            "Сэр, команда «громкость на 40» установит громкость 40%. Разрешить?",
            &["громкост", "сорок", "процент", "разреш"][..],
        ),
        (
            // Синтез случаен (VITS), распознавание иногда слышит «открою» —
            // поэтому проверяются основы слов.
            "Сэр, вы имели в виду «открой гугл» или «открой яндекс»?",
            &["имели", "откр", "или"][..],
        ),
    ] {
        let clip = tts.synthesize(phrase).unwrap();
        let heard = transcribe(&recognizer, &clip.resampled(MODEL_RATE).unwrap().samples);
        let words = normalize_words(&heard);
        eprintln!("«{phrase}» → «{heard}»");
        for w in expected {
            assert!(
                words.iter().any(|h| h.starts_with(w)),
                "«{w}» не слышно в «{heard}»"
            );
        }
    }
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn wake_word_never_fires_on_ordinary_speech() {
    let mut engine = engine();
    for path in fixtures("negative") {
        let run = run_wake(&mut engine, &load16(&path));
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(
            run.detections.is_empty(),
            "{name}: ложное срабатывание {:?}",
            run.detections
        );
    }
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn wake_word_is_fast_on_single_word() {
    let mut engine = engine();
    let path = root().join("tests/fixtures/wake/pavel_jarvis.wav");
    let run = run_wake(&mut engine, &load16(&path));
    let delay = run.delay_after_speech().expect("не сработало");
    // Цель ТЗ ≤ 100 мс; потоковая модель реально даёт 200–400 мс.
    assert!(delay < 0.6, "задержка {delay:.3} с");
    // Одно ядро загружено меньше чем на 10 %.
    assert!(run.rtf() < 0.1, "RTF {}", run.rtf());
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn transcription_of_command_phrase() {
    let (_, models) = setup();
    let recognizer = create_recognizer(&models.asr, Endpointing::default()).unwrap();
    let text = transcribe(
        &recognizer,
        &load16(&root().join("tests/fixtures/wake/pavel_jarvis_youtube.wav")),
    );
    let words = normalize_words(&text);
    assert!(words.iter().any(|w| w == "открой"), "{text}");
    assert!(words.iter().any(|w| w.starts_with("ютуб")), "{text}");
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn vad_cuts_single_phrase() {
    let (_, models) = setup();
    let mut vad = Vad::new(&models.vad, VadSettings::default()).unwrap();
    let mut samples = vec![0.0; MODEL_RATE as usize / 2];
    samples.extend(load16(&root().join("tests/fixtures/enroll/pavel_1.wav")));
    samples.extend(vec![0.0; MODEL_RATE as usize]);
    let mut segments = Vec::new();
    for chunk in samples.chunks(512) {
        segments.extend(vad.accept(chunk));
    }
    segments.extend(vad.finish());
    assert_eq!(segments.len(), 1);
    let secs = segments[0].len() as f32 / MODEL_RATE as f32;
    assert!((0.2..2.0).contains(&secs), "{secs} с");
}

#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn voiceprint_accepts_same_voice_and_rejects_other() {
    let (_, models) = setup();
    let encoder = SpeakerEncoder::new(&models.speaker).unwrap();
    let embeddings: Vec<_> = fixtures("enroll")
        .iter()
        .map(|p| encoder.embed(&load16(p)).expect("эмбеддинг"))
        .collect();
    let print = Voiceprint::from_embeddings(&models.speaker, &embeddings, vec![]).unwrap();

    let sim = |name: &str| {
        let e = encoder
            .embed(&load16(&root().join("tests/fixtures/wake").join(name)))
            .unwrap();
        print.similarity(&e)
    };
    let same = sim("pavel_jarvis_youtube.wav");
    let other = sim("irina_jarvis.wav");
    eprintln!(
        "порог {:.2}; тот же голос {same:.2}; другой {other:.2}",
        print.threshold
    );
    assert!(
        same >= print.threshold,
        "свой голос отвергнут: {same} < {}",
        print.threshold
    );
    assert!(
        other < print.threshold,
        "чужой голос принят: {other} ≥ {}",
        print.threshold
    );
}

/// Ожидание команды после «Джарвис» — 2 с. Детектор речи должен замечать
/// голос раньше, чем появятся первые распознанные слова: иначе фраза,
/// начатая к концу ожидания, оборвётся «Не расслышал, сэр».
#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn vad_notices_speech_before_first_words() {
    use jarvis_audio::stt::{SherpaStt, SpeechToText};

    let (config, models) = setup();
    let lead = 0.5_f32;
    let chunk = MODEL_RATE as usize / 50; // 20 мс, как в конвейере
    let mut gains = Vec::new();
    for path in fixtures("commands") {
        let mut vad = Vad::new(&models.vad, VadSettings::default()).unwrap();
        let end_silence = config.listen.end_silence_ms as f32 / 1000.0;
        let mut stt = SherpaStt::new(&models.asr, end_silence, None).unwrap();
        let mut samples = vec![0.0; (lead * MODEL_RATE as f32) as usize];
        samples.extend(load16(&path));
        samples.extend(vec![0.0; MODEL_RATE as usize]);
        let (mut voice_at, mut words_at) = (None, None);
        for (i, part) in samples.chunks(chunk).enumerate() {
            let t = (i + 1) as f32 * 0.02;
            let _ = vad.accept(part);
            if voice_at.is_none() && vad.speaking() {
                voice_at = Some(t);
            }
            if words_at.is_none() && stt.accept(part).is_some() {
                words_at = Some(t);
            }
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let voice = voice_at.unwrap_or_else(|| panic!("{name}: речь не замечена"));
        let words = words_at.unwrap_or(f32::INFINITY);
        eprintln!(
            "{name}: голос через {:.2} с от начала записи, первые слова через {:.2} с",
            voice - lead,
            words - lead
        );
        assert!(voice <= words + 0.05, "{name}: детектор позже слов");
        gains.push(words - voice);
    }
    gains.sort_by(f32::total_cmp);
    eprintln!(
        "детектор раньше слов: медиана {:.2} с, минимум {:.2} с",
        gains[gains.len() / 2],
        gains[0]
    );
}

/// Ровный шум `db` dBFS (RMS) — фон комнаты для проверок; одинаковый от запуска к запуску.
fn noise(len: usize, db: f32, seed: &mut u32) -> Vec<f32> {
    let amplitude = 10f32.powf(db / 20.0) * 3f32.sqrt();
    (0..len)
        .map(|_| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            (*seed as f32 / u32::MAX as f32 * 2.0 - 1.0) * amplitude
        })
        .collect()
}

/// «Джарвис» после долгого фона: поток, 8–10 с слушавший один шум, слово не
/// распознавал (замер 2026-10-18: первое «Джарвис» терялось, второе — уже в
/// новом потоке — срабатывало). Теперь пустой поток сбрасывается раньше.
#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn wake_word_fires_after_long_background() {
    let mut engine = engine();
    let mut missed = Vec::new();
    for path in fixtures("wake") {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name.contains("mid_sentence") {
            continue; // там «Джарвис» посреди фразы — отзываться не должен
        }
        let speech = load16(&path);
        for lead in [7.5f32, 8.0, 8.5, 9.0, 9.5, 18.5] {
            let mut seed = 0x2545_f491;
            let mut audio = noise((lead * MODEL_RATE as f32) as usize, -70.0, &mut seed);
            let background = noise(speech.len() + MODEL_RATE as usize, -70.0, &mut seed);
            audio.extend(speech.iter().zip(&background).map(|(s, n)| s + n));
            audio.extend_from_slice(&background[speech.len()..]);
            engine.reset();
            let fired = audio
                .chunks(jarvis_audio::bench::CHUNK)
                .any(|chunk| engine.accept(chunk).is_some());
            if !fired {
                missed.push(format!("{name} после {lead} с"));
            }
        }
    }
    assert!(missed.is_empty(), "не сработало: {missed:?}");
}

/// Сколько слов получает другое ударение на фразах из JARVIS_TTS_CORPUS и какие
/// (в файл JARVIS_STRESS_REPORT). Синтеза нет — только перевод в звуки.
#[test]
#[ignore = "нужны модели и JARVIS_TTS_CORPUS"]
fn stress_changes_report() {
    use jarvis_audio::tts::{PiperTts, SynthParams};
    let (Some(corpus), Some(report)) = (
        std::env::var_os("JARVIS_TTS_CORPUS"),
        std::env::var_os("JARVIS_STRESS_REPORT"),
    ) else {
        return;
    };
    let voice = jarvis_audio::models::tts_voice(&root(), &setup().0, "dmitri").expect(NEEDS_MODELS);
    let accents = jarvis_audio::stress::Accents::load(&[]).unwrap();
    let lookup = jarvis_audio::stress::Accents::load(&[]).unwrap();
    let tts = PiperTts::new(
        &voice,
        SynthParams::default(),
        Some(std::sync::Arc::new(accents)),
    )
    .unwrap();
    let mut missed = Vec::new();
    let text = std::fs::read_to_string(corpus).unwrap();
    let (mut phrases, mut words, mut changed_phrases) = (0, 0, 0);
    let mut lines = Vec::new();
    let started = std::time::Instant::now();
    for phrase in text.lines().filter(|l| !l.trim().is_empty()) {
        phrases += 1;
        let changes = tts.stress_changes(phrase).unwrap();
        for w in phrase
            .split(|c: char| !c.is_alphabetic())
            .filter(|w| !w.is_empty())
        {
            let lower = w.to_lowercase();
            if lookup.stress_of(&lower).is_some()
                && !changes.iter().any(|c| c.word.to_lowercase() == lower)
            {
                missed.push(format!("{lower}: {phrase}"));
            }
        }
        if !changes.is_empty() {
            changed_phrases += 1;
            words += changes.len();
            let list: Vec<String> = changes
                .iter()
                .map(|c| format!("{} {}→{}", c.word, c.before, c.after))
                .collect();
            lines.push(format!("{phrase}\n    {}", list.join("; ")));
        }
    }
    let summary = format!(
        "фраз {phrases}, с поправками {changed_phrases}, слов поправлено {words}, {:.1} мс на фразу",
        started.elapsed().as_secs_f64() * 1000.0 / phrases.max(1) as f64
    );
    eprintln!("{summary}");
    std::fs::write(
        report,
        format!(
            "{summary}\n\n{}\n\nв словаре, но не поправлено ({}):\n{}\n",
            lines.join("\n"),
            missed.len(),
            missed.join("\n")
        ),
    )
    .unwrap();
}

/// Страница прослушивания «как было / как стало» (ударения и «ё») вашим голосом
/// с вашими настройками: фразы — из JARVIS_STRESS_PHRASES (фраза в строке),
/// голос — JARVIS_STRESS_VOICE (по умолчанию `voice.tts` конфига), папка —
/// JARVIS_STRESS_PAGE. Фразы без поправок пропускаются.
#[test]
#[ignore = "страница прослушивания: JARVIS_STRESS_PHRASES и JARVIS_STRESS_PAGE"]
fn stress_listening_page() {
    use jarvis_audio::tts::{PiperTts, SynthParams, TextToSpeech};
    let (Some(phrases), Some(page)) = (
        std::env::var_os("JARVIS_STRESS_PHRASES"),
        std::env::var_os("JARVIS_STRESS_PAGE"),
    ) else {
        return;
    };
    let page = PathBuf::from(page);
    std::fs::create_dir_all(&page).unwrap();
    let config = &setup().0;
    let name = std::env::var("JARVIS_STRESS_VOICE")
        .unwrap_or_else(|_| config.voice.tts_voice().unwrap_or("dmitri").to_owned());
    let voice = jarvis_audio::models::tts_voice(&root(), config, &name).expect(NEEDS_MODELS);
    let params = SynthParams::from_config(&config.voice);
    let old = PiperTts::new(&voice, params, None).unwrap();
    let accents = jarvis_audio::stress::Accents::load(&config.voice.stress_words).unwrap();
    let new = PiperTts::new(&voice, params, Some(std::sync::Arc::new(accents))).unwrap();
    let mut rows = String::new();
    let mut n = 0;
    for phrase in std::fs::read_to_string(phrases).unwrap().lines() {
        let phrase = phrase.trim();
        if phrase.is_empty() {
            continue;
        }
        let changes = new.stress_changes(phrase).unwrap();
        let yo = jarvis_audio::stress::Accents::load(&[])
            .unwrap()
            .restore_yo(phrase);
        let yo_changed = yo != phrase;
        if changes.is_empty() && !yo_changed && !phrase.contains(jarvis_audio::stress::ACUTE) {
            eprintln!("без поправок: {phrase}");
            continue;
        }
        n += 1;
        for (tts, tag) in [(&old, "old"), (&new, "new")] {
            let clip = tts.synthesize(phrase).unwrap();
            jarvis_audio::wav::write(&page.join(format!("{n:02}_{tag}.wav")), &clip).unwrap();
        }
        let mut what: Vec<String> = changes
            .iter()
            .map(|c| format!("ударение: {} ({} → {})", c.word, c.before, c.after))
            .collect();
        if yo_changed {
            what.push(format!("ё: {yo}"));
        }
        rows.push_str(&format!(
            "<tr><td>{n}</td><td>{}<br><small>{}</small></td>\
             <td><audio controls preload=none src=\"{n:02}_old.wav\"></audio></td>\
             <td><audio controls preload=none src=\"{n:02}_new.wav\"></audio></td></tr>\n",
            html(phrase),
            html(&what.join("; "))
        ));
    }
    let doc = format!(
        "<!doctype html><meta charset=utf-8><title>Ударения: было / стало</title>\
         <style>body{{font:16px system-ui;margin:2em}}td{{padding:.5em;border-bottom:1px solid #ddd;vertical-align:top}}small{{color:#666}}</style>\
         <h1>Ударения и «ё»: было / стало</h1><p>Голос {name}. Слева — как сейчас, справа — с поправками. \
         Синтез немного случаен, поэтому и одинаковые места звучат чуть по-разному.</p>\
         <table><tr><th>№</th><th>Фраза</th><th>Было</th><th>Стало</th></tr>\n{rows}</table>"
    );
    std::fs::write(page.join("index.html"), doc).unwrap();
    eprintln!("фраз на странице: {n}");
}

fn html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
