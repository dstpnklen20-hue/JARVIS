//! Долгий процесс с построчным выводом (задача Claude Code): список
//! аргументов без командной оболочки, без окна консоли, в Job Object с
//! «завершить всё при закрытии» — отмена, тайм-аут и выход Джарвиса (даже
//! аварийный) завершают всё дерево процессов.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::os::windows::io::AsRawHandle as _;
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use super::OwnedHandle;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Сколько хранить из потока ошибок — для журнала.
const STDERR_LIMIT: usize = 4096;

/// Что пришло из вывода за время ожидания.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineWait {
    Line(String),
    /// За это время строк не было.
    Timeout,
    /// Вывод закрыт — процесс завершился (или закрыл свой вывод).
    Closed,
}

/// Запущенный процесс: строки его вывода, ожидание, завершение.
pub struct PipedChild {
    child: Child,
    job: Option<OwnedHandle>,
    lines: Receiver<String>,
    stderr: Arc<Mutex<Vec<u8>>>,
    readers: Vec<JoinHandle<()>>,
    finished: bool,
}

/// Запустить `program` в `working_dir`, убрав из окружения переменные
/// `env_remove`. `input` — текст на стандартный ввод (поток закрывается
/// после него): так текст не попадает в командную строку.
pub fn spawn_piped(
    program: &Path,
    args: &[String],
    working_dir: &Path,
    env_remove: &[String],
    input: Option<&str>,
) -> Result<PipedChild, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(working_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in env_remove {
        cmd.env_remove(name);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    let job = kill_on_close_job(&child);

    let mut readers = Vec::new();
    if let (Some(mut stdin), Some(text)) = (child.stdin.take(), input) {
        let bytes = text.as_bytes().to_vec();
        readers.push(std::thread::spawn(move || {
            // Процесс мог завершиться, не дочитав, — не ошибка для нас.
            let _ = stdin.write_all(&bytes);
        }));
    }
    let (tx, lines) = std::sync::mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        readers.push(std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf).trim_end().to_owned();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        }));
    }
    let stderr = Arc::new(Mutex::new(Vec::new()));
    if let Some(mut stream) = child.stderr.take() {
        let tail = Arc::clone(&stderr);
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Ok(mut out) = tail.lock() {
                    out.extend_from_slice(&buf[..n]);
                    let excess = out.len().saturating_sub(STDERR_LIMIT);
                    out.drain(..excess);
                }
            }
        }));
    }
    Ok(PipedChild {
        child,
        job,
        lines,
        stderr,
        readers,
        finished: false,
    })
}

/// Запустить консольную программу в своём окне консоли и не ждать, вне
/// Job Object (сессия Claude Code для человека — живёт сама по себе). Без
/// командной оболочки: строка запуска собирается из списка аргументов по
/// правилам Windows.
pub fn spawn_in_console(program: &Path, args: &[String], working_dir: &Path) -> Result<(), String> {
    let mut line = std::iter::once(quote_arg(&program.to_string_lossy()))
        .chain(args.iter().map(|a| quote_arg(a)))
        .collect::<Vec<_>>()
        .join(" ")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let app = super::wide(&program.to_string_lossy());
    let dir = super::wide(&working_dir.to_string_lossy());
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: SW_SHOWNORMAL as u16,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: все строки нуль-терминированы и живут до конца вызова; буфер
    // строки запуска изменяемый (CreateProcessW может писать в него);
    // структуры инициализированы, дескрипторы не наследуются.
    let ok = unsafe {
        CreateProcessW(
            app.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            dir.as_ptr(),
            &startup,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(format!(
            "{}: {}",
            program.display(),
            std::io::Error::last_os_error()
        ));
    }
    // Дескрипторы процесса и потока не нужны — закрыть.
    drop(OwnedHandle(info.hProcess));
    drop(OwnedHandle(info.hThread));
    Ok(())
}

/// Аргумент командной строки Windows: в кавычках, если нужно; обратные
/// косые перед кавычкой удваиваются (правила CommandLineToArgvW).
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            c => {
                out.extend(std::iter::repeat_n('\\', slashes));
                out.push(c);
                slashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

impl PipedChild {
    /// Следующая строка вывода (ждать не дольше `timeout`).
    pub fn next_line(&self, timeout: Duration) -> LineWait {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => LineWait::Line(line),
            Err(RecvTimeoutError::Timeout) => LineWait::Timeout,
            Err(RecvTimeoutError::Disconnected) => LineWait::Closed,
        }
    }

    /// Код выхода, если процесс завершился.
    pub fn try_wait(&mut self) -> Result<Option<i32>, String> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.finished = true;
                Ok(Some(status.code().unwrap_or(-1)))
            }
            Ok(None) => Ok(None),
            Err(e) => Err(format!("ожидание процесса: {e}")),
        }
    }

    /// Завершить всё дерево процессов и дождаться.
    pub fn kill(&mut self) {
        match &self.job {
            // SAFETY: дескриптор Job Object валиден, пока жив `self.job`.
            Some(job) => unsafe {
                TerminateJobObject(job.0, 1);
            },
            None => {
                let _ = self.child.kill();
            }
        }
        let _ = self.child.wait();
        self.finished = true;
    }

    /// Хвост потока ошибок (UTF-8 с заменой непонятного).
    pub fn stderr_tail(&self) -> String {
        self.stderr
            .lock()
            .map(|e| String::from_utf8_lossy(&e).trim().to_owned())
            .unwrap_or_default()
    }
}

impl Drop for PipedChild {
    fn drop(&mut self) {
        if !self.finished {
            self.kill();
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

/// Job Object, который при закрытии дескриптора завершает всё в нём.
fn kill_on_close_job(child: &Child) -> Option<OwnedHandle> {
    // SAFETY: создаём безымянный Job Object с атрибутами по умолчанию.
    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return None;
    }
    let job = OwnedHandle(job);
    // SAFETY: структура из одних чисел — нулевое значение допустимо.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: job валиден; указатель и размер — нашей структуры нужного класса.
    let set = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    // Не вышло — Job Object всё равно годится для отмены (`kill`), только
    // аварийный выход Джарвиса не завершит процесс сам.
    let _ = set;
    // SAFETY: оба дескриптора валидны: job только что создан, процесс
    // принадлежит живому `child`.
    let ok = unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) };
    (ok != 0).then_some(job)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_quoted_like_command_line_to_argv() {
        assert_eq!(quote_arg("--desktop"), "--desktop");
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(
            quote_arg(r"C:\Program Files\x.exe"),
            r#""C:\Program Files\x.exe""#
        );
        assert_eq!(quote_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_arg(r"dir with\"), r#""dir with\\""#);
    }
}
