//! espeak-ng, встроенный в sherpa-onnx (статическая библиотека `espeak-ng.lib` —
//! её сборку подключает крейт `sherpa-onnx`): текст → звуки (IPA) по фразам.
//!
//! Это та же функция, которой Piper внутри sherpa-onnx превращает текст в звуки
//! (`espeak_TextToPhonemesWithTerminator` из форка espeak-ng для Piper), поэтому
//! звуки совпадают с прежним путём синтеза до символа. Свой вызов нужен, чтобы
//! поправить ударения в звуках до того, как их получит голос.
//!
//! espeak-ng не потокобезопасен и хранит состояние глобально: все вызовы идут
//! под одним замком. Инициализация — один раз на процесс, первыми данными
//! (как и в sherpa-onnx: `std::call_once`).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::Mutex;

// Константы из speak_lib.h форка espeak-ng для Piper.
const AUDIO_OUTPUT_SYNCHRONOUS: c_int = 2;
const ESPEAK_CHARS_AUTO: c_int = 0;
const PHONEMES_IPA: c_int = 0x02;
const EE_OK: c_int = 0;
/// Не завершать процесс при ошибке запуска (без него espeak зовёт `exit(1)`).
const INITIALIZE_DONT_EXIT: c_int = 0x8000;
/// Файлы данных, без которых espeak не запустится (их же проверяет sherpa-onnx).
pub const REQUIRED_DATA: [&str; 4] = ["phontab", "phonindex", "phondata", "intonations"];

unsafe extern "C" {
    fn espeak_Initialize(
        output: c_int,
        buflength: c_int,
        path: *const c_char,
        options: c_int,
    ) -> c_int;
    fn espeak_SetVoiceByName(name: *const c_char) -> c_int;
    fn espeak_TextToPhonemesWithTerminator(
        textptr: *mut *const c_void,
        textmode: c_int,
        phonememode: c_int,
        terminator: *mut c_int,
    ) -> *const c_char;
}

#[derive(Debug, thiserror::Error)]
pub enum EspeakError {
    #[error("в данных espeak-ng {path} нет файла {file}")]
    MissingData { path: String, file: &'static str },
    #[error("в espeak-ng нет голоса «{0}»")]
    Voice(String),
    #[error("в тексте или пути нулевой символ")]
    Nul,
    #[error("espeak-ng не смог разобрать текст")]
    Text,
}

/// Одна фраза (clause) espeak: звуки, вид знака в конце и где она кончилась в тексте.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clause {
    /// Звуки IPA, слова через пробел.
    pub phonemes: String,
    /// Код конца фразы (`CLAUSE_*` из piper-phonemize): точка, запятая, вопрос…
    pub terminator: i32,
    /// Байтовое смещение в тексте, до которого espeak дочитал эту фразу.
    pub text_end: usize,
}

/// Путь данных, с которым espeak уже запущен (`None` — ещё не запускали).
static STATE: Mutex<Option<String>> = Mutex::new(None);

/// espeak уже запущен в этом процессе другим кодом (голос sherpa-onnx с `data_dir`
/// запускает его сам, один раз): не запускать второй раз — повторный
/// `espeak_Initialize` оставляет espeak с испорченными данными (падение по памяти).
/// В Джарвисе таких голосов нет; нужно для сравнения со старым путём в тестах.
pub fn assume_initialized(data_dir: &str) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.is_none() {
        *state = Some(data_dir.to_owned());
    }
}

/// Текст → фразы со звуками. `data_dir` — папка `espeak-ng-data` голоса
/// (используется только при первом вызове в процессе), `voice` — голос espeak («ru»).
pub fn phonemize(data_dir: &str, voice: &str, text: &str) -> Result<Vec<Clause>, EspeakError> {
    let text_c = CString::new(text).map_err(|_| EspeakError::Nul)?;
    let voice_c = CString::new(voice).map_err(|_| EspeakError::Nul)?;
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.is_none() {
        // Неполные данные espeak не сообщает (с DONT_EXIT возвращает частоту, без него —
        // завершает процесс), поэтому файлы проверяются заранее, как в sherpa-onnx.
        if let Some(file) = REQUIRED_DATA
            .into_iter()
            .find(|f| !std::path::Path::new(data_dir).join(f).is_file())
        {
            return Err(EspeakError::MissingData {
                path: data_dir.to_owned(),
                file,
            });
        }
        let path = CString::new(data_dir).map_err(|_| EspeakError::Nul)?;
        // SAFETY: `path` — строка с нулём в конце и живёт до конца вызова;
        // остальные аргументы — числа. Вызов под замком `STATE`.
        unsafe {
            espeak_Initialize(
                AUDIO_OUTPUT_SYNCHRONOUS,
                0,
                path.as_ptr(),
                INITIALIZE_DONT_EXIT,
            )
        };
        *state = Some(data_dir.to_owned());
    }
    // SAFETY: `voice_c` — строка с нулём в конце, живёт до конца вызова; под замком.
    if unsafe { espeak_SetVoiceByName(voice_c.as_ptr()) } != EE_OK {
        return Err(EspeakError::Voice(voice.to_owned()));
    }
    let start: *const c_void = text_c.as_ptr().cast();
    let mut ptr = start;
    let mut clauses = Vec::new();
    // Защита от зацикливания: фраз не больше, чем байтов в тексте (+ запас).
    for _ in 0..=text.len() + 1 {
        if ptr.is_null() {
            return Ok(clauses);
        }
        let mut terminator: c_int = 0;
        // SAFETY: `ptr` указывает внутрь `text_c` (строка с нулём в конце,
        // живёт до конца функции) — espeak сдвигает его по тексту или ставит
        // NULL в конце; `terminator` — наша переменная. Вызов под замком.
        let out = unsafe {
            espeak_TextToPhonemesWithTerminator(
                &mut ptr,
                ESPEAK_CHARS_AUTO,
                PHONEMES_IPA,
                &mut terminator,
            )
        };
        if out.is_null() {
            return Err(EspeakError::Text);
        }
        // SAFETY: espeak вернул строку с нулём в конце из своего буфера; она
        // действительна до следующего вызова espeak — копируем её сразу, под замком.
        let phonemes = unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned();
        let text_end = if ptr.is_null() {
            text.len()
        } else {
            ptr.addr().saturating_sub(start.addr()).min(text.len())
        };
        clauses.push(Clause {
            phonemes,
            terminator,
            text_end,
        });
    }
    Err(EspeakError::Text)
}
