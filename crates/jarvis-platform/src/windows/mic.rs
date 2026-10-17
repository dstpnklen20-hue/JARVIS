//! Микрофон в «сыром» режиме WASAPI (`AUDCLNT_STREAMOPTIONS_RAW`): звук без
//! обработки драйвера и программ производителя — шумоподавления (Acer
//! Purified Voice), эффектов DTS и Realtek.
//!
//! Зачем: на ноутбуке пользователя обычный захват проходит через
//! шумоподавление, которое в паузах глушит звук до нуля и открывается только
//! на речь — начало первого слова после тишины срезается, и «Джарвис»
//! срабатывал со второго раза. Замер 2026-10-18 тишины комнаты (окна по
//! 50 мс): обычный режим — от полной тишины (−180 dBFS) до −40, сырой —
//! ровные −58…−61 (живой шум микрофона).
//!
//! Поток захвата — свой (COM-объекты WASAPI живут в нём): ждёт событие
//! устройства, сводит каналы в моно в заранее выделенный буфер и отдаёт
//! отсчёты получателю. Получатель не должен блокироваться.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMOPTIONS_RAW, AudioCategory_Speech, AudioClientProperties, DEVICE_STATE_ACTIVE,
    IAudioCaptureClient, IAudioClient2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    WAVEFORMATEX, eCapture, eConsole,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::core::GUID;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::OwnedHandle;

/// Поддерживает ли устройство сырой режим
/// (`PKEY_Devices_AudioDevice_RawProcessingSupported`).
const PKEY_RAW_SUPPORTED: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb),
    pid: 2,
};
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// Буфер устройства, сотни наносекунд (200 мс).
const DEVICE_BUFFER_HNS: i64 = 2_000_000;
/// Сколько ждать события устройства, прежде чем проверить флаг остановки, мс.
const WAIT_MS: u32 = 100;
/// Моно-буфер на пакет: секунда при 48 кГц (пакеты — по 10 мс).
const MONO_FRAMES: usize = 48_000;

/// Получатель моно-отсчётов (вызывается в потоке захвата).
pub type MicSink = Box<dyn FnMut(&[f32]) + Send>;
/// Захват сломался (микрофон отключили и т. п.) — один раз, с причиной.
pub type MicFailed = Box<dyn FnOnce(String) + Send>;

/// Открытый микрофон; захват идёт, пока объект жив.
pub struct RawMic {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    sample_rate: u32,
    device_name: String,
}

impl RawMic {
    /// Открывает микрофон в сыром режиме: `None` — системный по умолчанию,
    /// иначе первый, в имени которого есть `device` (без учёта регистра).
    /// Ошибка — устройства нет, сырой режим не поддерживается или не
    /// открылся: тогда стоит открыть микрофон обычным способом.
    pub fn open(device: Option<&str>, sink: MicSink, failed: MicFailed) -> Result<Self, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let wanted = device.map(str::to_lowercase);
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("jarvis-mic".into())
            .spawn(move || run(wanted, ready_tx, thread_stop, sink, failed))
            .map_err(|e| format!("поток микрофона не запустился: {e}"))?;
        match ready_rx.recv() {
            Ok(Ok((sample_rate, device_name))) => Ok(Self {
                stop,
                thread: Some(thread),
                sample_rate,
                device_name,
            }),
            Ok(Err(why)) => {
                let _ = thread.join();
                Err(why)
            }
            Err(_) => {
                let _ = thread.join();
                Err("поток микрофона завершился при открытии".into())
            }
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn device_name(&self) -> &str {
        &self.device_name
    }
}

impl Drop for RawMic {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            // Поток проверяет флаг не реже раза в WAIT_MS.
            let _ = thread.join();
        }
    }
}

/// Открытый поток захвата (только внутри потока микрофона).
struct Opened {
    client: IAudioClient2,
    capture: IAudioCaptureClient,
    event: OwnedHandle,
    channels: usize,
    sample_rate: u32,
    device_name: String,
}

type Ready = mpsc::Sender<Result<(u32, String), String>>;

fn run(
    wanted: Option<String>,
    ready: Ready,
    stop: Arc<AtomicBool>,
    mut sink: MicSink,
    failed: MicFailed,
) {
    // SAFETY: COM для этого потока; парный CoUninitialize — в конце.
    let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    // Все COM-объекты освобождаются внутри — до CoUninitialize.
    match open(wanted.as_deref()) {
        Err(why) => {
            let _ = ready.send(Err(why));
        }
        Ok(opened) => {
            let _ = ready.send(Ok((opened.sample_rate, opened.device_name.clone())));
            if let Err(e) = pump(&opened, &stop, &mut sink) {
                failed(format!(
                    "микрофон «{}»: {}",
                    opened.device_name,
                    e.message()
                ));
            }
            // SAFETY: остановка запущенного клиента; ошибка не важна — он уходит.
            let _ = unsafe { opened.client.Stop() };
        }
    }
    if init.is_ok() {
        // SAFETY: парный вызов к успешному CoInitializeEx в этом потоке.
        unsafe { CoUninitialize() };
    }
}

/// Читает пакеты, пока не попросят остановиться или устройство не сломается.
fn pump(opened: &Opened, stop: &AtomicBool, sink: &mut MicSink) -> windows::core::Result<()> {
    let mut mono = vec![0.0f32; MONO_FRAMES];
    while !stop.load(Ordering::Acquire) {
        // SAFETY: событие живо (OwnedHandle) всё время цикла.
        unsafe { WaitForSingleObject(opened.event.0, WAIT_MS) };
        loop {
            // SAFETY: стандартный цикл IAudioCaptureClient: GetBuffer →
            // чтение `frames` кадров по `channels` f32 → ReleaseBuffer.
            unsafe {
                if opened.capture.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                opened
                    .capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let frames = frames as usize;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let mut done = 0;
                while done < frames {
                    let n = (frames - done).min(mono.len());
                    if silent || data.is_null() {
                        mono[..n].fill(0.0);
                    } else {
                        let samples = std::slice::from_raw_parts(
                            (data as *const f32).add(done * opened.channels),
                            n * opened.channels,
                        );
                        downmix(samples, opened.channels, &mut mono[..n]);
                    }
                    sink(&mono[..n]);
                    done += n;
                }
                opened.capture.ReleaseBuffer(frames as u32)?;
            }
        }
    }
    Ok(())
}

/// Среднее по каналам каждого кадра.
fn downmix(interleaved: &[f32], channels: usize, out: &mut [f32]) {
    for (frame, o) in interleaved.chunks_exact(channels).zip(out.iter_mut()) {
        *o = frame.iter().sum::<f32>() / channels as f32;
    }
}

fn open(wanted: Option<&str>) -> Result<Opened, String> {
    fn com(what: &'static str) -> impl Fn(windows::core::Error) -> String {
        move |e| format!("{what}: {}", e.message())
    }
    // SAFETY: стандартная последовательность Core Audio API; интерфейсы
    // освобождаются автоматически (Drop у windows-rs), формат — CoTaskMemFree.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(com("устройства"))?;
        let device = match wanted {
            None => enumerator
                .GetDefaultAudioEndpoint(eCapture, eConsole)
                .map_err(com("микрофон по умолчанию"))?,
            Some(part) => find_device(&enumerator, part)?,
        };
        let store = device
            .OpenPropertyStore(STGM_READ)
            .map_err(com("свойства микрофона"))?;
        let device_name = store
            .GetValue(&PKEY_Device_FriendlyName)
            .map(|v| v.to_string())
            .unwrap_or_default();
        let raw = store
            .GetValue(&PKEY_RAW_SUPPORTED)
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false);
        if !raw {
            return Err(format!("«{device_name}» не поддерживает сырой режим"));
        }
        let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).map_err(com("клиент"))?;
        let props = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Speech,
            Options: AUDCLNT_STREAMOPTIONS_RAW,
        };
        client
            .SetClientProperties(&props)
            .map_err(com("сырой режим"))?;
        let format = client.GetMixFormat().map_err(com("формат"))?;
        let checked = float_format(format);
        let initialized = match checked {
            Ok(_) => client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    DEVICE_BUFFER_HNS,
                    0,
                    format,
                    None,
                )
                .map_err(com("открытие")),
            Err(ref why) => Err(why.clone()),
        };
        CoTaskMemFree(Some(format as *const _));
        let (channels, sample_rate) = checked?;
        initialized?;
        let event = CreateEventW(std::ptr::null(), 0, 0, std::ptr::null());
        if event.is_null() {
            return Err("событие микрофона не создалось".into());
        }
        let event = OwnedHandle(event);
        client
            .SetEventHandle(HANDLE(event.0))
            .map_err(com("событие"))?;
        let capture: IAudioCaptureClient = client.GetService().map_err(com("захват"))?;
        client.Start().map_err(com("запуск"))?;
        Ok(Opened {
            client,
            capture,
            event,
            channels,
            sample_rate,
            device_name,
        })
    }
}

/// Первое активное устройство записи, в имени которого есть `part` (строчными).
fn find_device(enumerator: &IMMDeviceEnumerator, part: &str) -> Result<IMMDevice, String> {
    // SAFETY: перечисление устройств Core Audio API, интерфейсы — с Drop.
    unsafe {
        let all = enumerator
            .EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)
            .map_err(|e| format!("устройства: {}", e.message()))?;
        let count = all.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(device) = all.Item(i) else { continue };
            let name = device
                .OpenPropertyStore(STGM_READ)
                .and_then(|s| s.GetValue(&PKEY_Device_FriendlyName))
                .map(|v| v.to_string().to_lowercase())
                .unwrap_or_default();
            if name.contains(part) {
                return Ok(device);
            }
        }
    }
    Err(format!("микрофон «{part}» не найден"))
}

/// Каналы и частота, если формат — 32-битный float (так в общем режиме почти всегда).
///
/// # Safety
/// `format` — указатель из GetMixFormat, ещё не освобождённый.
unsafe fn float_format(format: *const WAVEFORMATEX) -> Result<(usize, u32), String> {
    // SAFETY: GetMixFormat вернул действительную структуру; поля читаются
    // копированием (структура упакована).
    let (tag, bits, channels, rate, size) = unsafe {
        (
            (*format).wFormatTag,
            (*format).wBitsPerSample,
            (*format).nChannels,
            (*format).nSamplesPerSec,
            (*format).cbSize,
        )
    };
    let float = match tag {
        WAVE_FORMAT_IEEE_FLOAT => true,
        // За WAVEFORMATEX: wValidBitsPerSample (2), dwChannelMask (4), SubFormat (GUID).
        WAVE_FORMAT_EXTENSIBLE if size >= 22 => {
            // SAFETY: cbSize ≥ 22 — за заголовком лежит хвост
            // WAVEFORMATEXTENSIBLE; читаем GUID без выравнивания.
            let sub = unsafe {
                let tail = (format as *const u8).add(size_of::<WAVEFORMATEX>() + 6);
                std::ptr::read_unaligned(tail as *const GUID)
            };
            sub == SUBTYPE_IEEE_FLOAT
        }
        _ => false,
    };
    if float && bits == 32 && channels > 0 {
        Ok((usize::from(channels), rate))
    } else {
        Err(format!(
            "формат микрофона не float32 (tag {tag}, {bits} бит)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_averages_channels() {
        let mut out = [0.0; 2];
        downmix(&[0.5, -0.5, 0.25, 0.75], 2, &mut out);
        assert_eq!(out, [0.0, 0.5]);
        let mut out = [0.0; 3];
        downmix(&[0.1, 0.2, 0.3], 1, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3]);
    }

    /// Живая проверка на настоящем микрофоне: открывается в сыром режиме и
    /// отдаёт звук. Запуск: `cargo test -p jarvis-platform raw_mic -- --ignored`.
    #[test]
    #[ignore = "открывает микрофон"]
    fn raw_mic_delivers_samples() {
        let got = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&got);
        let mic = RawMic::open(
            None,
            Box::new(move |s| {
                counter.fetch_add(s.len(), Ordering::Relaxed);
            }),
            Box::new(|why| panic!("{why}")),
        )
        .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let n = got.load(Ordering::Relaxed);
        eprintln!(
            "{}: {} Гц, {n} отсчётов за 0.5 с",
            mic.device_name(),
            mic.sample_rate()
        );
        drop(mic);
        // Хотя бы 0.3 с звука даже при 16 кГц.
        assert!(n > 4800, "{n}");
    }
}
