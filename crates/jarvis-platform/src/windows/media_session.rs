//! «Пауза» и «продолжи» через сеансы воспроизведения Windows (то же, чем
//! управляет панель громкости): выбор плеера — [`crate::media_pick`].

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};

use crate::media_pick::{MediaWish, PlayState, SessionInfo, pick};

/// Что сделано.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaDone {
    /// Поставлены на паузу (приложения).
    Paused(Vec<String>),
    /// Продолжено (приложение).
    Resumed(String),
    /// «Продолжи», а что-то уже играет — делать нечего.
    AlreadyPlaying,
    /// Подходящего нет: ничего не играет / на паузе только мессенджер.
    Nothing,
    /// Windows не знает ни одного плеера.
    NoSessions,
}

/// Почему не вышло.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaFail {
    /// Сеансы Windows недоступны — можно нажать клавишу, как раньше.
    Unavailable(String),
    /// Выбранный плеер отказался или не ответил — клавишу не нажимать: её
    /// Windows отдала бы, может быть, голосовому в Telegram.
    Refused(String),
}

/// Сколько ждать ответа Windows и плеера.
const PLAYER_WAIT: Duration = Duration::from_secs(3);

/// Что Джарвис сам поставил на паузу последним (для «продолжи»).
static PAUSED_BY_US: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn err(e: windows::core::Error) -> String {
    e.message().to_string()
}

/// Дождаться WinRT-операции не дольше [`PLAYER_WAIT`] (у `join` предела нет:
/// зависший браузер подвесил бы поток действия навсегда). Состояние 0 —
/// «ещё идёт» (`AsyncStatus::Started`).
macro_rules! wait {
    ($op:expr) => {{
        let op = $op;
        let start = Instant::now();
        loop {
            match op.Status().map_err(err) {
                Err(e) => break Err(e),
                Ok(status) if status.0 == 0 && start.elapsed() < PLAYER_WAIT => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Ok(status) if status.0 == 0 => {
                    let _ = op.Cancel();
                    break Err("нет ответа за 3 с".to_owned());
                }
                Ok(_) => break op.GetResults().map_err(err),
            }
        }
    }};
}

fn manager() -> Result<Manager, String> {
    let op = Manager::RequestAsync().map_err(err)?;
    wait!(op)
}

fn locked() -> std::sync::MutexGuard<'static, Vec<String>> {
    PAUSED_BY_US.lock().unwrap_or_else(|p| p.into_inner())
}

/// Сеансы воспроизведения — только посмотреть (самопроверка, тесты).
pub fn media_sessions() -> Result<Vec<SessionInfo>, String> {
    let mut out = Vec::new();
    for session in manager()?.GetSessions().map_err(err)? {
        out.push(info_of(&session));
    }
    Ok(out)
}

fn info_of(session: &Session) -> SessionInfo {
    let app = session
        .SourceAppUserModelId()
        .map(|h| h.to_string())
        .unwrap_or_default();
    let state = match session.GetPlaybackInfo().and_then(|i| i.PlaybackStatus()) {
        Ok(Status::Playing) => PlayState::Playing,
        Ok(Status::Paused) => PlayState::Paused,
        Ok(Status::Stopped) => PlayState::Stopped,
        _ => PlayState::Other,
    };
    SessionInfo { app, state }
}

/// Вместе с итогом — строка для лога: какие были сеансы и что выбрано.
pub fn media_session(wish: MediaWish) -> Result<(MediaDone, String), MediaFail> {
    // WinRT: windows-rs сам входит в многопоточную квартиру COM, если поток
    // ещё не инициализирован.
    let manager = manager().map_err(MediaFail::Unavailable)?;
    let current = manager
        .GetCurrentSession()
        .ok()
        .and_then(|s| s.SourceAppUserModelId().ok())
        .map(|h| h.to_string());
    let mut sessions: Vec<(Session, SessionInfo)> = Vec::new();
    let list = manager
        .GetSessions()
        .map_err(|e| MediaFail::Unavailable(err(e)))?;
    for session in list {
        let info = info_of(&session);
        sessions.push((session, info));
    }
    if sessions.is_empty() {
        return Ok((MediaDone::NoSessions, String::new()));
    }
    // Текущий сеанс Windows — первым: при равенстве выбирается он.
    if let Some(current) = &current {
        sessions.sort_by_key(|(_, info)| &info.app != current);
    }
    let infos: Vec<SessionInfo> = sessions.iter().map(|(_, info)| info.clone()).collect();
    // Копией: замок не держится, пока ждём плеер.
    let ours = locked().clone();
    let chosen = pick(&infos, wish, &ours);
    let mut report =
        format!("сеансы {infos:?}, выбрано {chosen:?}, Джарвис ставил на паузу {ours:?}");
    if chosen.is_empty() {
        let playing = infos.iter().any(|i| i.state == PlayState::Playing);
        if wish != MediaWish::Pause && playing {
            return Ok((MediaDone::AlreadyPlaying, report));
        }
        return Ok((MediaDone::Nothing, report));
    }
    if wish == MediaWish::Pause {
        let mut paused = Vec::new();
        for i in chosen {
            let (session, info) = &sessions[i];
            let result = session
                .TryPauseAsync()
                .map_err(err)
                .and_then(|op| wait!(op));
            match result {
                Ok(true) => paused.push(info.app.clone()),
                Ok(false) => report.push_str(&format!("; {} отказался ставить на паузу", info.app)),
                Err(e) => report.push_str(&format!("; {}: пауза не прошла: {e}", info.app)),
            }
        }
        if paused.is_empty() {
            return Err(MediaFail::Refused(format!(
                "плеер не поставился на паузу ({report})"
            )));
        }
        *locked() = paused.clone();
        return Ok((MediaDone::Paused(paused), report));
    }
    let (session, info) = &sessions[chosen[0]];
    let result = session.TryPlayAsync().map_err(err).and_then(|op| wait!(op));
    match result {
        Ok(true) => {
            locked().retain(|a| a != &info.app);
            Ok((MediaDone::Resumed(info.app.clone()), report))
        }
        Ok(false) => Err(MediaFail::Refused(format!(
            "плеер {} отказался продолжить",
            info.app
        ))),
        Err(e) => Err(MediaFail::Refused(format!("{}: {e}", info.app))),
    }
}

#[cfg(test)]
mod tests {
    /// Живая проверка (только чтение): `cargo test -p jarvis-platform media_sessions -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn media_sessions_are_listed() {
        let sessions = super::media_sessions().unwrap();
        println!("{sessions:#?}");
    }
}
