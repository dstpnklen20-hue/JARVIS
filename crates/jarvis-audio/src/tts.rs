//! Синтез речи (раздел 4.5 ТЗ) — для динамических ответов: вопрос-разрешение
//! с описанием команды, «вы имели в виду X или Y?», позже ответы LLM.
//!
//! Движок за трейтом [`TextToSpeech`]. Основная реализация — Piper (VITS)
//! в sherpa-onnx: тот же движок, что у распознавания, офлайн, русские голоса
//! под MIT-лицензией.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsVitsModelConfig,
};

use crate::AudioError;
use crate::models::path_str;
use crate::stress::{self, Accents, Sentence};
use crate::wav::Clip;

/// Как звучит синтез: темп и «случайность» Piper (см. `voice.tts_noise`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SynthParams {
    /// 1.0 — обычный темп; больше — быстрее.
    pub speed: f32,
    /// Шум в голосе (noise_scale).
    pub noise: f32,
    /// Разброс длительности звуков (noise_scale_w).
    pub noise_w: f32,
}

impl Default for SynthParams {
    /// Значения Piper по умолчанию.
    fn default() -> Self {
        Self {
            speed: 1.0,
            noise: 0.667,
            noise_w: 0.8,
        }
    }
}

impl SynthParams {
    pub fn from_config(voice: &jarvis_core::config::Voice) -> Self {
        Self {
            speed: voice.tts_speed,
            noise: voice.tts_noise,
            noise_w: voice.tts_noise_w,
        }
    }
}

/// Сменный движок синтеза.
pub trait TextToSpeech: Send {
    fn synthesize(&self, text: &str) -> Result<Clip, AudioError>;
}

/// Файлы голоса Piper.
#[derive(Debug, Clone)]
pub struct VoiceModel {
    pub model: PathBuf,
    pub tokens: PathBuf,
    /// Данные espeak-ng (правила произношения).
    pub data_dir: PathBuf,
}

impl VoiceModel {
    /// Голос из распакованной папки `vits-piper-…` (первый .onnx в ней).
    pub fn from_dir(dir: &Path) -> Option<Self> {
        let model = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .find(|p| p.extension().is_some_and(|e| e == "onnx"))?;
        Some(Self {
            model,
            tokens: dir.join("tokens.txt"),
            data_dir: dir.join("espeak-ng-data"),
        })
    }
}

/// Голос Piper. Текст переводит в звуки espeak-ng (встроенный в sherpa-onnx),
/// здесь же поправляются ударения и «ё» ([`crate::stress`]), а голос получает
/// готовые звуки: sherpa-onnx в режиме словаря, где каждое «слово» — один звук
/// (`s<номер>`). Без поправок звучание совпадает с прежним путём до отсчёта
/// (тест `phoneme_path_is_bit_exact`).
pub struct PiperTts {
    tts: OfflineTts,
    /// 1.0 — обычный темп; больше — быстрее.
    speed: f32,
    /// Папка `espeak-ng-data` голоса (путь, понятный espeak).
    data_dir: String,
    /// Звук → номер у голоса.
    tokens: HashMap<char, i64>,
    /// Номера начала и конца предложения (`^`, `$`).
    bos: i64,
    eos: i64,
    accents: Option<Arc<Accents>>,
}

/// Голос espeak для русских голосов Piper (`voice` в их метаданных).
const ESPEAK_VOICE: &str = "ru";

impl PiperTts {
    /// `accents` — словари ударений и «ё» (`None` — звуки как у espeak).
    pub fn new(
        voice: &VoiceModel,
        params: SynthParams,
        accents: Option<Arc<Accents>>,
    ) -> Result<Self, AudioError> {
        // Данные espeak проверяются заранее, как раньше в sherpa-onnx: без них espeak
        // не запустится, а сам об этом не сообщает.
        if let Some(file) = jarvis_platform::espeak::REQUIRED_DATA
            .into_iter()
            .find(|f| !voice.data_dir.join(f).is_file())
        {
            return Err(AudioError::ModelLoad {
                what: "синтеза речи (неполные данные espeak-ng)",
                path: voice.data_dir.join(file),
            });
        }
        let tokens_text =
            std::fs::read_to_string(&voice.tokens).map_err(|source| AudioError::Read {
                path: voice.tokens.clone(),
                source,
            })?;
        let tokens = parse_tokens(&tokens_text);
        let bad_tokens = || AudioError::ModelLoad {
            what: "синтеза речи (нет звуков ^ $ _ в tokens.txt)",
            path: voice.tokens.clone(),
        };
        let (Some(&bos), Some(&eos), Some(&pad)) =
            (tokens.get(&'^'), tokens.get(&'$'), tokens.get(&'_'))
        else {
            return Err(bad_tokens());
        };
        // Запасное место для временных файлов — папка моделей (если путь к временной
        // папке с русскими буквами и без короткого имени, sherpa-onnx его не откроет).
        let spare = voice.model.parent().and_then(Path::parent);
        let files = SoundFiles::write(&tokens, pad, spare).map_err(AudioError::VoiceFiles)?;
        let config = OfflineTtsConfig {
            model: OfflineTtsModelConfig {
                vits: OfflineTtsVitsModelConfig {
                    model: Some(path_str(&voice.model)),
                    tokens: Some(path_str(&files.tokens)),
                    lexicon: Some(path_str(&files.lexicon)),
                    noise_scale: params.noise,
                    noise_scale_w: params.noise_w,
                    ..Default::default()
                },
                num_threads: 2,
                ..Default::default()
            },
            ..Default::default()
        };
        let tts = OfflineTts::create(&config).ok_or_else(|| AudioError::ModelLoad {
            what: "синтеза речи",
            path: voice.model.clone(),
        })?;
        drop(files);
        let engine = Self {
            tts,
            speed: params.speed,
            data_dir: path_str(&voice.data_dir),
            tokens,
            bos,
            eos,
            accents,
        };
        // Прогрев: первый синтез заметно медленнее. Заодно espeak: не запустился —
        // голоса нет (раньше это ловил sherpa-onnx при создании голоса).
        if let Err(e @ AudioError::Phonemes(_)) = engine.synthesize("Готов.") {
            return Err(e);
        }
        Ok(engine)
    }

    /// Какие слова фразы получат другое ударение (для проверки и страницы прослушивания).
    pub fn stress_changes(&self, text: &str) -> Result<Vec<stress::Restressed>, AudioError> {
        Ok(self.phonemes_with_changes(&clean_text(text))?.1)
    }

    /// Текст → предложения звуков (с поправленными ударениями).
    fn phonemes(&self, text: &str) -> Result<Vec<Sentence>, AudioError> {
        let (sentences, changed) = self.phonemes_with_changes(text)?;
        for c in &changed {
            tracing::debug!(target: "tts", word = %c.word, before = %c.before, after = %c.after, "ударение");
        }
        Ok(sentences)
    }

    fn phonemes_with_changes(
        &self,
        text: &str,
    ) -> Result<(Vec<Sentence>, Vec<stress::Restressed>), AudioError> {
        let (text, marks) = stress::take_acute_marks(text);
        let text = match &self.accents {
            Some(accents) => accents.restore_yo_except(&text, &marks),
            None => text,
        };
        let clauses = jarvis_platform::espeak::phonemize(&self.data_dir, ESPEAK_VOICE, &text)
            .map_err(AudioError::Phonemes)?;
        Ok(stress::sentences(
            &text,
            &clauses,
            self.accents.as_deref(),
            &marks,
        ))
    }

    /// Предложение звуков → вход голоса: «s<номер>» через пробел.
    fn sentence_input(&self, sentence: &[char]) -> String {
        let mut out = format!("s{}", self.bos);
        for c in sentence {
            // Неизвестный голосу звук пропускается — как у sherpa-onnx.
            if let Some(id) = self.tokens.get(c) {
                out.push_str(&format!(" s{id}"));
            }
        }
        out.push_str(&format!(" s{}", self.eos));
        out
    }
}

/// tokens.txt голоса: «звук номер» по строке; строка из одного номера — пробел
/// (как `ReadTokens` в sherpa-onnx).
fn parse_tokens(text: &str) -> HashMap<char, i64> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (sym, id) = match trimmed.rsplit_once(char::is_whitespace) {
            Some((sym, id)) => (sym.trim(), id),
            None => (" ", trimmed),
        };
        let mut chars = sym.chars();
        if let (Some(c), None, Ok(id)) = (chars.next(), chars.next(), id.parse()) {
            out.entry(c).or_insert(id);
        }
    }
    out
}

/// Временные tokens.txt и lexicon.txt режима «звуки напрямую»: звук номер N —
/// слово `sN`, разделитель слов (пробел) — пауза `_`, которую Piper ставит между
/// звуками. sherpa-onnx читает их при создании голоса, потом папка удаляется.
struct SoundFiles {
    dir: PathBuf,
    tokens: PathBuf,
    lexicon: PathBuf,
}

impl SoundFiles {
    fn write(tokens: &HashMap<char, i64>, pad: i64, spare: Option<&Path>) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "jarvis-tts-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let temp = std::env::temp_dir();
        let readable = |base: &Path| path_str(base).is_ascii();
        let dir = match spare {
            Some(spare) if !readable(&temp) && readable(spare) => spare.join(name),
            _ => temp.join(name),
        };
        std::fs::create_dir_all(&dir)?;
        let files = Self {
            tokens: dir.join("tokens.txt"),
            lexicon: dir.join("lexicon.txt"),
            dir,
        };
        let mut ids: Vec<i64> = tokens.values().copied().collect();
        ids.sort_unstable();
        ids.dedup();
        let mut tok = format!("{pad}\n");
        let mut lex = String::new();
        for id in ids {
            tok.push_str(&format!("s{id} {id}\n"));
            lex.push_str(&format!("s{id} s{id}\n"));
        }
        std::fs::write(&files.tokens, tok)?;
        std::fs::write(&files.lexicon, lex)?;
        Ok(files)
    }
}

impl Drop for SoundFiles {
    fn drop(&mut self) {
        // Свои временные файлы; не вышло — останутся во временной папке.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Текст для синтеза: без управляющих символов (нулевой символ уронил бы
/// библиотеку) и лишних пробелов.
pub fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl TextToSpeech for PiperTts {
    fn synthesize(&self, text: &str) -> Result<Clip, AudioError> {
        let text = clean_text(text);
        let failed = || AudioError::ModelLoad {
            what: "синтеза речи (генерация)",
            path: PathBuf::new(),
        };
        if text.is_empty() {
            return Err(failed());
        }
        let config = GenerationConfig {
            speed: self.speed,
            ..Default::default()
        };
        let sentences = self.phonemes(&text)?;
        if sentences.is_empty() {
            return Err(failed());
        }
        // Как sherpa-onnx: каждое предложение отдельно, звук подряд.
        let mut samples = Vec::new();
        let mut sample_rate = 22_050;
        for sentence in &sentences {
            let input = self.sentence_input(sentence);
            let audio = self
                .tts
                .generate_with_config::<fn(&[f32], f32) -> bool>(&input, &config, None)
                .ok_or_else(failed)?;
            samples.extend_from_slice(audio.samples());
            sample_rate = u32::try_from(audio.sample_rate()).unwrap_or(22_050);
        }
        Ok(Clip {
            samples,
            sample_rate,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_parsed_like_sherpa() {
        let t = parse_tokens("_ 0\n^ 1\n$ 2\n  3\nˈ 120\nab 7\n\r\n");
        assert_eq!(t.get(&'_'), Some(&0));
        assert_eq!(t.get(&'^'), Some(&1));
        assert_eq!(t.get(&' '), Some(&3));
        assert_eq!(t.get(&'ˈ'), Some(&120));
        assert_eq!(t.len(), 5, "многосимвольные звуки не нужны: {t:?}");
    }

    #[test]
    fn text_is_cleaned() {
        assert_eq!(clean_text("  Да,\nсэр.\0 "), "Да, сэр.");
        assert_eq!(clean_text("\t"), "");
    }
}
