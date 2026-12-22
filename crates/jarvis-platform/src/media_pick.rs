//! Какой плеер поставить на паузу или продолжить — среди сеансов
//! воспроизведения Windows (браузер с ютубом, Spotify, голосовые Telegram…).
//!
//! Раньше «пауза» и «продолжи» нажимали одну мультимедиа-клавишу, а Windows
//! отдаёт её последнему заявившему о себе плееру: при видео в браузере
//! включалось голосовое в Telegram (2026-12-21). Теперь «пауза» трогает только
//! то, что играет, а «продолжи» — то, что Джарвис сам поставил на паузу, или
//! подходящее по слову («видео» — браузер, «музыку» — плеер); мессенджеры —
//! никогда. Чистые функции — для тестов.

/// Состояние сеанса.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayState {
    Playing,
    Paused,
    /// Остановлен (доиграл список): «продолжи» запустит, но после паузы.
    Stopped,
    Other,
}

/// Что попросили.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaWish {
    Pause,
    Resume,
    ResumeVideo,
    ResumeMusic,
}

/// Сеанс: приложение (AppUserModelId) и состояние.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub app: String,
    pub state: PlayState,
}

/// Чьё приложение — по AppUserModelId (`Firefox…`, `Spotify.exe`,
/// `TelegramDesktop…`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppKind {
    Browser,
    Messenger,
    Music,
    Other,
}

pub fn app_kind(app: &str) -> AppKind {
    // Firefox называет себя хешем папки установки — 16 шестнадцатеричных
    // знаков («308046B0AF4A39CB»), без слова «firefox».
    if app.len() == 16 && app.chars().all(|c| c.is_ascii_hexdigit()) {
        return AppKind::Browser;
    }
    let app = app.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| app.contains(w));
    if has(&[
        "telegram",
        "whatsapp",
        "discord",
        "viber",
        "skype",
        "teams",
        "vk messenger",
        "vkmessenger",
        "slack",
        "zoom",
    ]) {
        AppKind::Messenger
    } else if has(&[
        "firefox",
        "chrome",
        "msedge",
        "edge",
        "opera",
        "yandex.browser",
        "yandexbrowser",
        "browser",
        "vivaldi",
        "brave",
        "arc",
    ]) {
        AppKind::Browser
    } else if has(&[
        "spotify",
        "music",
        "музык",
        "aimp",
        "foobar",
        "winamp",
        "vlc",
        "deezer",
        "tidal",
        "itunes",
        "zune",
        "groove",
        "mediaplayer",
    ]) {
        AppKind::Music
    } else {
        AppKind::Other
    }
}

/// Номера сеансов, с которыми работать. Пауза — все играющие (мессенджеры
/// тоже: голосовое, которое играет, — тоже звук); продолжить — не больше
/// одного: что-то уже играет — ничего. `paused_by_us` — приложения, которые
/// Джарвис сам поставил на паузу последними; сеансы — текущий первым.
pub fn pick(sessions: &[SessionInfo], wish: MediaWish, paused_by_us: &[String]) -> Vec<usize> {
    if wish == MediaWish::Pause {
        return (0..sessions.len())
            .filter(|&i| sessions[i].state == PlayState::Playing)
            .collect();
    }
    if sessions.iter().any(|s| s.state == PlayState::Playing) {
        return Vec::new();
    }
    let wanted = match wish {
        MediaWish::ResumeVideo => Some(AppKind::Browser),
        MediaWish::ResumeMusic => Some(AppKind::Music),
        _ => None,
    };
    let score = |s: &SessionInfo| {
        let kind = app_kind(&s.app);
        let mut score = if s.state == PlayState::Paused { 1 } else { 0 };
        if wanted == Some(kind) {
            score += 4;
        }
        if paused_by_us.iter().any(|a| a == &s.app) {
            score += 2;
        }
        score
    };
    let mut best: Option<(usize, i32)> = None;
    for (i, s) in sessions.iter().enumerate() {
        let candidate = matches!(s.state, PlayState::Paused | PlayState::Stopped);
        if !candidate || app_kind(&s.app) == AppKind::Messenger {
            continue;
        }
        let sc = score(s);
        if best.is_none_or(|(_, b)| sc > b) {
            best = Some((i, sc));
        }
    }
    best.map(|(i, _)| vec![i]).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(app: &str, state: PlayState) -> SessionInfo {
        SessionInfo {
            app: app.into(),
            state,
        }
    }

    const TG: &str = "TelegramDesktop.TelegramDesktop.Store";
    const FF: &str = "308046B0AF4A39CB";
    const FIREFOX: &str = "Firefox-308046B0AF4A39CB";
    const SPOTIFY: &str = "Spotify.exe";

    #[test]
    fn kinds() {
        assert_eq!(app_kind(TG), AppKind::Messenger);
        assert_eq!(app_kind(FIREFOX), AppKind::Browser);
        assert_eq!(app_kind("Chrome"), AppKind::Browser);
        assert_eq!(app_kind(SPOTIFY), AppKind::Music);
        assert_eq!(app_kind("Telegram.TelegramDesktop"), AppKind::Messenger);
        assert_eq!(
            app_kind("Microsoft.ZuneMusic_8wekyb3d8bbwe!Microsoft.ZuneMusic"),
            AppKind::Music
        );
        assert_eq!(app_kind(FF), AppKind::Browser, "Firefox — хеш папки");
        assert_eq!(app_kind("Notepad"), AppKind::Other);
    }

    #[test]
    fn case_of_2026_12_21_video_playing_voice_message_paused() {
        // Видео в браузере играет, голосовое Telegram на паузе.
        let sessions = [s(TG, PlayState::Paused), s(FIREFOX, PlayState::Playing)];
        assert_eq!(pick(&sessions, MediaWish::Pause, &[]), [1]);
        // Так Firefox назвался на этом компьютере.
        let real = [s(TG, PlayState::Paused), s(FF, PlayState::Paused)];
        assert_eq!(pick(&real, MediaWish::ResumeVideo, &[]), [1]);
        assert_eq!(pick(&real, MediaWish::Resume, &[]), [1]);
        // После паузы — продолжить видео, а не голосовое.
        let sessions = [s(TG, PlayState::Paused), s(FIREFOX, PlayState::Paused)];
        let ours = [FIREFOX.to_owned()];
        assert_eq!(pick(&sessions, MediaWish::Resume, &ours), [1]);
        assert_eq!(pick(&sessions, MediaWish::Resume, &[]), [1]);
        assert_eq!(pick(&sessions, MediaWish::ResumeVideo, &[]), [1]);
    }

    #[test]
    fn pause_never_starts_and_resume_never_doubles() {
        let paused = [s(TG, PlayState::Paused), s(FIREFOX, PlayState::Paused)];
        assert!(pick(&paused, MediaWish::Pause, &[]).is_empty());
        let playing = [
            s(FIREFOX, PlayState::Playing),
            s(SPOTIFY, PlayState::Paused),
        ];
        assert!(pick(&playing, MediaWish::Resume, &[]).is_empty());
        assert!(pick(&playing, MediaWish::ResumeMusic, &[]).is_empty());
    }

    #[test]
    fn messengers_are_never_resumed_but_are_paused() {
        let only_tg = [s(TG, PlayState::Paused)];
        assert!(pick(&only_tg, MediaWish::Resume, &[TG.to_owned()]).is_empty());
        let tg_playing = [s(TG, PlayState::Playing), s(FIREFOX, PlayState::Playing)];
        assert_eq!(pick(&tg_playing, MediaWish::Pause, &[]), [0, 1]);
    }

    #[test]
    fn resume_prefers_the_named_kind_then_ours_then_current() {
        let sessions = [s(SPOTIFY, PlayState::Paused), s(FIREFOX, PlayState::Paused)];
        assert_eq!(pick(&sessions, MediaWish::ResumeVideo, &[]), [1]);
        assert_eq!(
            pick(&sessions, MediaWish::ResumeMusic, &[FIREFOX.to_owned()]),
            [0]
        );
        // Без слова — то, что Джарвис ставил на паузу.
        assert_eq!(
            pick(&sessions, MediaWish::Resume, &[FIREFOX.to_owned()]),
            [1]
        );
        // Ничего не ставил — текущий (первый).
        assert_eq!(pick(&sessions, MediaWish::Resume, &[]), [0]);
        // Доигравший плеер тоже продолжается, но стоящий на паузе — раньше.
        let stopped = [s(SPOTIFY, PlayState::Stopped)];
        assert_eq!(pick(&stopped, MediaWish::ResumeMusic, &[]), [0]);
        let both = [
            s(SPOTIFY, PlayState::Stopped),
            s(FIREFOX, PlayState::Paused),
        ];
        assert_eq!(pick(&both, MediaWish::Resume, &[]), [1]);
        assert!(pick(&[], MediaWish::Resume, &[]).is_empty());
    }
}
