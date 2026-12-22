//! Связка исполнителей действий с системой: реализация
//! `jarvis_actions::System` через `jarvis_platform`.

use std::time::Duration;

use jarvis_actions::{CancelToken, ProcessEnd, ProcessResult, ProcessSpec, System};
use jarvis_core::commands::{MediaOp, PowerOp};

pub struct PlatformSystem;

/// «Пауза» / «продолжи» по сеансам Windows. Сеансы недоступны или Windows
/// не знает плееров — «продолжи» нажимает клавишу, как раньше; «пауза» — нет
/// (клавиша могла бы что-то включить). Выбранный плеер отказался — ошибка
/// («Не удалось, сэр»), без клавиши: её Windows отдала бы, может быть,
/// голосовому в Telegram.
fn media_by_session(wish: jarvis_platform::media_pick::MediaWish) -> Result<(), String> {
    use jarvis_platform::media_pick::MediaWish;
    use jarvis_platform::{MediaDone, MediaFail};
    let pause = wish == MediaWish::Pause;
    let key = || jarvis_platform::media_key(jarvis_platform::MediaKey::PlayPause, 1);
    match jarvis_platform::media_session(wish) {
        Ok((MediaDone::Paused(apps), report)) => {
            tracing::info!(?apps, %report, "поставлено на паузу");
            Ok(())
        }
        Ok((MediaDone::Resumed(app), report)) => {
            tracing::info!(%app, %report, "продолжено");
            Ok(())
        }
        Ok((MediaDone::AlreadyPlaying, report)) => {
            tracing::info!(?wish, %report, "уже играет — продолжать нечего");
            Ok(())
        }
        Ok((MediaDone::Nothing, report)) => {
            tracing::info!(?wish, %report, "подходящего плеера нет");
            if pause {
                Ok(()) // ничего не играет — пауза и так
            } else {
                Err("на паузе нечего продолжить".into())
            }
        }
        Ok((MediaDone::NoSessions, _)) if pause => {
            tracing::info!("Windows не знает плееров — ставить на паузу нечего");
            Ok(())
        }
        Ok((MediaDone::NoSessions, _)) => {
            tracing::info!(?wish, "Windows не знает плееров — клавиша, как раньше");
            key()
        }
        Err(MediaFail::Unavailable(e)) if pause => {
            Err(format!("сеансы воспроизведения недоступны: {e}"))
        }
        Err(MediaFail::Unavailable(e)) => {
            tracing::warn!(?wish, error = %e, "сеансы воспроизведения недоступны — клавиша");
            key()
        }
        Err(MediaFail::Refused(e)) => Err(e),
    }
}

impl System for PlatformSystem {
    fn open_url(&self, url: &str) -> Result<(), String> {
        jarvis_platform::open_url(url)
    }

    fn media_key(&self, op: MediaOp, presses: u32) -> Result<(), String> {
        use jarvis_platform::MediaKey as K;
        use jarvis_platform::media_pick::MediaWish as W;
        let wish = match op {
            MediaOp::Pause => Some(W::Pause),
            MediaOp::Play => Some(W::Resume),
            MediaOp::PlayVideo => Some(W::ResumeVideo),
            MediaOp::PlayMusic => Some(W::ResumeMusic),
            _ => None,
        };
        if let Some(wish) = wish {
            return media_by_session(wish);
        }
        let key = match op {
            MediaOp::PlayPause => K::PlayPause,
            MediaOp::Next => K::Next,
            MediaOp::Previous => K::Previous,
            MediaOp::Stop => K::Stop,
            MediaOp::VolumeUp => K::VolumeUp,
            MediaOp::VolumeDown => K::VolumeDown,
            MediaOp::Mute => K::Mute,
            MediaOp::VolumeSet => return Err("volume_set — это не клавиша".into()),
            MediaOp::Pause | MediaOp::Play | MediaOp::PlayVideo | MediaOp::PlayMusic => {
                return Err("пауза и продолжение — не клавиша".into());
            }
        };
        jarvis_platform::media_key(key, presses)
    }

    fn set_volume(&self, percent: u32) -> Result<(), String> {
        jarvis_platform::set_volume(percent)
    }

    fn spawn_detached(&self, spec: &ProcessSpec) -> Result<(), String> {
        jarvis_platform::spawn_detached(&spec.program, &spec.args, spec.working_dir.as_deref())
    }

    fn run_process(
        &self,
        spec: &ProcessSpec,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<ProcessResult, String> {
        let (end, output) = jarvis_platform::run_and_wait(
            &spec.program,
            &spec.args,
            spec.working_dir.as_deref(),
            spec.hide_window,
            timeout,
            cancel.flag(),
        )?;
        let end = match end {
            jarvis_platform::RunEnd::Exited(code) => ProcessEnd::Exited(code),
            jarvis_platform::RunEnd::TimedOut => ProcessEnd::TimedOut,
            jarvis_platform::RunEnd::Cancelled => ProcessEnd::Cancelled,
        };
        Ok(ProcessResult { end, output })
    }

    fn press_keys(&self, vks: &[u16], hold: Duration) -> Result<(), String> {
        jarvis_platform::press_keys(vks, hold)
    }

    fn power(&self, op: PowerOp) -> Result<(), String> {
        use jarvis_platform::Power as P;
        jarvis_platform::power(match op {
            PowerOp::Lock => P::Lock,
            PowerOp::Sleep => P::Sleep,
            PowerOp::Logoff => P::Logoff,
            PowerOp::Restart => P::Restart,
            PowerOp::Shutdown => P::Shutdown,
        })
    }

    fn activate_tab(&self, matches: &dyn Fn(&str) -> bool) -> Result<Option<String>, String> {
        jarvis_platform::activate_browser_tab(matches)
    }

    fn focus_app(&self, name: &str) -> Result<bool, String> {
        jarvis_platform::focus_app(name)
    }

    fn focus_browser(&self) -> bool {
        jarvis_platform::focus_browser()
    }

    fn process_running(&self, name: &str) -> Result<bool, String> {
        jarvis_platform::process_running(name)
    }

    fn close_app(&self, name: &str) -> Result<usize, String> {
        jarvis_platform::close_app(name)
    }
}
