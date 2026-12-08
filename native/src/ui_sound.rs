//! The interface's sounds: the XMB's own, from the user's firmware (`system_plugin.rco`, read by
//! `nagare_scene::firmware::rco_sounds`), played as the console plays them - the cursor's tick as the settings scroll
//! (at once as a scroll begins, then each uiSoundScrollPt points) and as a tab is picked, the option menu's as the settings open, cancel's as they
//! close, and the system's ok and no (NG: Japanese English for no good) for what Nagare tells you while they show (the firmware read, an update found or
//! failed), and ok as a tab turns an overlay on (Post the metering, Resources the perf overlay). Nagare ships none: without a firmware it is silent. (The firmware's own `snd_error` is all but empty, so
//! an error takes `snd_system_ng`, as the console's notices of failure do.)
//!
//! One thread mixes them into a shared-mode WASAPI stream kept a few hundredths of a second ahead (uiSoundLeadMs), so a
//! tick follows its scroll at once. The stream opens with the first sound and closes after uiSoundIdleSec of quiet:
//! nothing holds the audio device while all is still. Windows only; never under `--test`.

#![cfg_attr(not(windows), allow(dead_code, unused_imports))]

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nagare_scene::firmware::{Assets, Sound};

/// Why the interface plays a sound: each has its sound and its own volume, under uiSoundVolume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ui {
    /// The settings scrolled: the cursor's tick.
    Scroll,
    /// A tab picked, or the departures' chip that picks one: the cursor's tick.
    Tab,
    /// The settings opened, as the console's option menu does.
    Open,
    /// The settings closed: cancel.
    Close,
    /// A notice of something done: the system's ok.
    Done,
    /// A notice of something failed: the system's NG.
    Fail,
    /// A tab turning its overlay on: the system's OK, as a notice of something done.
    Overlay,
}

impl Ui {
    const ALL: [Ui; 7] = [Ui::Scroll, Ui::Tab, Ui::Open, Ui::Close, Ui::Done, Ui::Fail, Ui::Overlay];

    fn label(self) -> &'static str {
        match self {
            Ui::Scroll | Ui::Tab => "snd_cursor",
            Ui::Open => "snd_option",
            Ui::Close => "snd_cancel",
            Ui::Done | Ui::Overlay => "snd_system_ok",
            Ui::Fail => "snd_system_ng",
        }
    }

    /// Its volume's setting.
    fn key(self) -> &'static str {
        match self {
            Ui::Scroll => "uiSoundScrollVolume",
            Ui::Tab => "uiSoundTabVolume",
            Ui::Open => "uiSoundOpenVolume",
            Ui::Close => "uiSoundCloseVolume",
            Ui::Done => "uiSoundDoneVolume",
            Ui::Fail => "uiSoundFailVolume",
            Ui::Overlay => "uiSoundOverlayVolume",
        }
    }

    /// The reason whose volume `key` is: the panel's play button beside it plays that.
    pub fn of_key(key: &str) -> Option<Ui> {
        Ui::ALL.into_iter().find(|u| u.key() == key)
    }
}

/// What the frame loop last handed over: the firmware's assets, whether its sounds play, and the settings that play
/// them.
struct State {
    firmware: Option<Arc<Assets>>,
    on: bool,
    volume: f32,
    volumes: [f32; Ui::ALL.len()],
    gap: Duration,
    scroll_pt: f32,
    scroll_idle: Duration,
    lead_ms: f64,
    idle_sec: f64,
    last: [Option<Instant>; Ui::ALL.len()],
    mixer: Option<Sender<Voice>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    firmware: None,
    on: false,
    volume: 0.0,
    volumes: [0.0; Ui::ALL.len()],
    gap: Duration::ZERO,
    scroll_pt: 0.0,
    scroll_idle: Duration::ZERO,
    lead_ms: 30.0,
    idle_sec: 3.0,
    last: [None; Ui::ALL.len()],
    mixer: None,
});

/// The firmware's assets, from the frame loop (None without one), whether to stay silent (a test, which still shows
/// the play symbol), and the native settings: uiSounds, the volumes, the least time between two of a reason's sounds,
/// the points of scrolling per tick, the stillness after which a scroll ticks at once, how far ahead the stream is
/// kept and how long it stays open in quiet.
pub fn set(firmware: Option<Arc<Assets>>, silent: bool, n: &nagare_scene::settings::NativeSettings) {
    use nagare_scene::settings::Params;
    if let Ok(mut s) = STATE.lock() {
        s.firmware = firmware;
        s.on = !silent && n.ui_sounds != 0.0 && n.ui_sound_volume > 0.0;
        s.volume = n.ui_sound_volume.max(0.0) as f32;
        for (i, u) in Ui::ALL.iter().enumerate() {
            s.volumes[i] = n.get(u.key()).unwrap_or(1.0).max(0.0) as f32;
        }
        s.gap = Duration::from_secs_f64(n.ui_sound_gap_ms.max(0.0) / 1000.0);
        s.scroll_pt = n.ui_sound_scroll_pt.max(1.0) as f32;
        s.scroll_idle = Duration::from_secs_f64(n.ui_sound_scroll_idle_ms.max(0.0) / 1000.0);
        s.lead_ms = n.ui_sound_lead_ms.clamp(5.0, 200.0);
        s.idle_sec = n.ui_sound_idle_sec.max(0.5);
    }
}

/// The firmware's assets while one is read: for the panel's play symbol.
pub fn firmware() -> Option<Arc<Assets>> {
    STATE.lock().ok().and_then(|s| s.firmware.clone())
}

/// The points of scrolling per tick of the cursor, and how long the panel must have been still for a scroll to tick at
/// once; None while there is nothing to play.
pub fn scroll_step() -> Option<(f32, Duration)> {
    STATE.lock().ok().filter(|s| s.on && s.firmware.is_some()).map(|s| (s.scroll_pt, s.scroll_idle))
}

/// Plays `which`, unless it played less than uiSoundGapMs ago.
pub fn play(which: Ui) {
    start(which, false);
}

/// Plays `which` as its play button asks: at once, whatever played last.
pub fn preview(which: Ui) {
    start(which, true);
}

fn start(which: Ui, now_anyway: bool) {
    let Ok(mut s) = STATE.lock() else { return };
    if !s.on {
        return;
    }
    let Some(sound) = s.firmware.as_ref().and_then(|a| a.sound(which.label())) else { return };
    let i = Ui::ALL.iter().position(|u| *u == which).unwrap_or(0);
    let now = Instant::now();
    if !now_anyway && s.last[i].is_some_and(|t| now - t < s.gap) {
        return;
    }
    s.last[i] = Some(now);
    let voice = Voice { sound, at: 0.0, gain: s.volume * s.volumes[i] };
    let (lead, idle) = (s.lead_ms, s.idle_sec);
    if let Some(tx) = &s.mixer {
        if tx.send(voice.clone()).is_ok() {
            return;
        }
    }
    // The mixer's thread, the first time, or again after it gave up.
    let (tx, rx) = mpsc::channel();
    let _ = tx.send(voice);
    match std::thread::Builder::new().name("ui sound".into()).spawn(move || mixer(rx, lead, idle)) {
        Ok(_) => s.mixer = Some(tx),
        Err(e) => eprintln!("ui sound: no thread for it: {e}"),
    }
}

/// A sound playing: where in it, in its own frames, and how loud.
#[derive(Clone)]
struct Voice {
    sound: Arc<Sound>,
    at: f64,
    gain: f32,
}

/// The stream's rate; a sound at another is stepped through at its own.
const RATE: u32 = 48_000;

/// Mixes the voices' next `frames` into `out`, stereo, and drops the voices that end.
fn mix(voices: &mut Vec<Voice>, out: &mut [f32]) {
    out.fill(0.0);
    for v in voices.iter_mut() {
        let step = v.sound.rate as f64 / RATE as f64;
        let len = v.sound.stereo.len() / 2;
        for frame in out.as_chunks_mut::<2>().0 {
            let i = v.at as usize;
            if i >= len {
                break;
            }
            frame[0] += v.sound.stereo[2 * i] * v.gain;
            frame[1] += v.sound.stereo[2 * i + 1] * v.gain;
            v.at += step;
        }
    }
    for s in out.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
    voices.retain(|v| (v.at as usize) < v.sound.stereo.len() / 2);
}

/// The mixer's thread: a stream for each burst of sounds, opened at the first and closed after `idle` seconds of quiet.
fn mixer(rx: Receiver<Voice>, lead_ms: f64, idle: f64) {
    while let Ok(first) = rx.recv() {
        if let Err(e) = stream(&rx, first, lead_ms, idle) {
            eprintln!("ui sound: {e}");
        }
    }
}

#[cfg(windows)]
fn stream(rx: &Receiver<Voice>, first: Voice, lead_ms: f64, idle: f64) -> Result<(), String> {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let failed = |what: &str, e: windows::core::Error| format!("{what}: {e}");
    let mut voices = vec![first];
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| failed("no audio", e))?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| failed("no output", e))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| failed("the output", e))?;
        let format = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // A tenth of a second of room, in 100 ns units; only `lead_ms` of it is kept filled.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None).map_err(|e| failed("the output refused it", e))?;
        let render: IAudioRenderClient = client.GetService().map_err(|e| failed("the output", e))?;
        let room = client.GetBufferSize().map_err(|e| failed("the output", e))? as usize;
        let lead = ((lead_ms / 1000.0 * RATE as f64) as usize).min(room);
        let mut started = false;
        let mut quiet = Instant::now();
        let mut scratch = Vec::new();
        loop {
            let padding = client.GetCurrentPadding().map_err(|e| failed("the output", e))? as usize;
            let n = lead.saturating_sub(padding);
            if n > 0 && !voices.is_empty() {
                scratch.resize(n * 2, 0.0);
                mix(&mut voices, &mut scratch);
                let into = render.GetBuffer(n as u32).map_err(|e| failed("the output", e))?;
                std::ptr::copy_nonoverlapping(scratch.as_ptr(), into.cast::<f32>(), n * 2);
                render.ReleaseBuffer(n as u32, 0).map_err(|e| failed("the output", e))?;
                if !started {
                    client.Start().map_err(|e| failed("the output", e))?;
                    started = true;
                }
            }
            if !voices.is_empty() || padding > 0 {
                quiet = Instant::now();
            } else if quiet.elapsed().as_secs_f64() > idle {
                let _ = client.Stop();
                return Ok(());
            }
            // A new sound wakes it at once; otherwise it tops the stream up every few milliseconds.
            match rx.recv_timeout(Duration::from_millis(4)) {
                Ok(v) => voices.push(v),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            while let Ok(v) = rx.try_recv() {
                voices.push(v);
            }
        }
    }
}

#[cfg(not(windows))]
fn stream(_rx: &Receiver<Voice>, _first: Voice, _lead_ms: f64, _idle: f64) -> Result<(), String> {
    Err("Windows only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_and_ends() {
        let sound = Arc::new(Sound { rate: RATE, stereo: vec![0.5, -0.5, 0.25, -0.25, 1.0, 1.0] });
        let mut voices = vec![Voice { sound: sound.clone(), at: 0.0, gain: 1.0 }, Voice { sound, at: 1.0, gain: 2.0 }];
        let mut out = vec![0.0; 6];
        mix(&mut voices, &mut out);
        assert_eq!(out, vec![1.0, -1.0, 1.0, 1.0, 1.0, 1.0]);
        assert!(voices.is_empty());
    }
}
