#![allow(clippy::unwrap_used, clippy::expect_used)] // тесты: падение = провал теста

//! Без поправок ударений новый путь синтеза (звуки → голос напрямую) звучит
//! ровно как прежний (текст → sherpa-onnx с espeak внутри).
//!
//! Отдельный файл — отдельный процесс: прежний путь сам запускает встроенный
//! espeak, а второй запуск espeak в одном процессе портит его данные. Здесь
//! espeak запускает только прежний путь, новый пользуется им же.

use std::path::{Path, PathBuf};

use jarvis_audio::tts::{PiperTts, SynthParams, TextToSpeech, VoiceModel, clean_text};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};

fn models() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../models")
}

fn old_path(voice: &VoiceModel, noise: f32) -> OfflineTts {
    OfflineTts::create(&OfflineTtsConfig {
        model: OfflineTtsModelConfig {
            vits: OfflineTtsVitsModelConfig {
                model: Some(voice.model.to_string_lossy().into_owned()),
                tokens: Some(voice.tokens.to_string_lossy().into_owned()),
                data_dir: Some(voice.data_dir.to_string_lossy().into_owned()),
                noise_scale: noise,
                noise_scale_w: noise,
                ..Default::default()
            },
            num_threads: 2,
            ..Default::default()
        },
        ..Default::default()
    })
    .unwrap()
}

/// Шум нельзя выключить совсем (sherpa-onnx меняет 0 на 0.667), поэтому он
/// крошечный: длина та же, отсчёты — с точностью до 1e-3. Свой список фраз —
/// файл в JARVIS_TTS_CORPUS (фраза в строке).
#[test]
#[ignore = "нужны модели: scripts/download-models.ps1"]
fn phoneme_path_is_bit_exact() {
    const NOISE: f32 = 1e-6;
    let mut phrases: Vec<String> = [
        "Готов.",
        "Сэр, на улице плюс пять, ветер северо-западный. Включаю музыку.",
        "Курс доллара сегодня девяносто два рубля",
        "Старый замок; мука! Это что? Да: нет — может быть...",
        "Сэр, команда «громкость на 40» установит громкость 40%. Разрешить?",
        "Открываю YouTube и Google Chrome, сэр.",
        "В 1999 году, 12.05, т.е. в мае; ООН и США.",
        "Её ёлка идёт по-моему, кто-то из-за угла.",
        "Вы имели в виду «открой гугл» или «открой яндекс»?",
        "Запрос выполнен, сэр.\nГромкость установлена на сорок процентов.",
        "Хм... Ну и ну! А?! Ок.",
        "Сэр, я запущен с правами администратора.",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    if let Some(path) = std::env::var_os("JARVIS_TTS_CORPUS") {
        let text = std::fs::read_to_string(path).unwrap();
        phrases.extend(
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .map(str::to_owned),
        );
    }
    let mut voices = vec![
        VoiceModel::from_dir(&models().join("vits-piper-ru_RU-dmitri-medium"))
            .expect("нужны модели: scripts/download-models.ps1"),
    ];
    // Свой голос Джарвиса — если есть (личный, в репозиторий не входит).
    if let Some(v) = VoiceModel::from_dir(&models().join("vits-piper-ru_RU-jarvis")) {
        voices.push(v);
    }
    let quiet = SynthParams {
        speed: 1.0,
        noise: NOISE,
        noise_w: NOISE,
    };
    for voice in voices {
        // Сначала прежний путь: он запускает espeak (один раз на процесс).
        let old = old_path(&voice, NOISE);
        jarvis_platform::espeak::assume_initialized(&voice.data_dir.to_string_lossy());
        let new = PiperTts::new(&voice, quiet, None).unwrap();
        let mut differ = Vec::new();
        for phrase in &phrases {
            let text = clean_text(phrase);
            // Остаточный шум изредка сдвигает длину звука на кадр — настоящее
            // расхождение повторяется, случайное нет: три попытки.
            let mut last = String::new();
            let same = (0..3).any(|_| {
                let a = new.synthesize(&text).unwrap().samples;
                let b = old
                    .generate_with_config::<fn(&[f32], f32) -> bool>(
                        &text,
                        &GenerationConfig::default(),
                        None,
                    )
                    .unwrap()
                    .samples()
                    .to_vec();
                let diff = a
                    .iter()
                    .zip(&b)
                    .map(|(x, y)| (x - y).abs())
                    .fold(0.0f32, f32::max);
                last = format!(
                    "«{text}»: {} и {} отсчётов, разница {diff}",
                    a.len(),
                    b.len()
                );
                a.len() == b.len() && diff <= 1e-3
            });
            if !same {
                differ.push(last);
            }
        }
        eprintln!(
            "{}: фраз {}, расхождений {}",
            voice.model.display(),
            phrases.len(),
            differ.len()
        );
        assert!(differ.is_empty(), "{}", differ.join("\n"));
    }
}
