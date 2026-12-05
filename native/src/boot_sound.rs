//! The boot sound: a sound of the user's own, played once as Nagare starts (bootSound) - every start, or only the one
//! Windows makes at sign-in. Nagare ships no sound and fetches none: it plays `boot-sound.wav` from beside the config,
//! if the user has put one there, and is silent without it. (The console's own start-up sound is in its firmware,
//! which is Sony's; `cargo xtask boot-sound FILE` turns the user's own copy of it into that file, and
//! `native/README.md` says where it lies.)
//!
//! It plays as the background is first seen, as the console's plays with its start: the file is read and readied on a
//! thread of its own as the app starts (`prepare`), and the frame loop gives the cue (`Cue::go`) on the frame the
//! XMB's start begins with nothing over it - after the first start's benchmark and card, and after the epilepsy
//! warning when that shows before the start.
//!
//! It is played through WASAPI's shared mode with a second of buffer, refilled every tenth of a second by a thread
//! raised above the app's own lowered priority and let out of its EcoQoS (cpu.rs), so that a busy start - the shaders
//! compiling, the benchmark - cannot starve it. (Windows' PlaySound streamed it through small buffers on a thread of the
//! app's, which stuttered.) Windows only; never under `--test`, nor when the watchdog or an update starts the app again.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

/// Whether the sound is playing now, so that the panel's Play does not lay a second over it.
static PLAYING: AtomicBool = AtomicBool::new(false);

/// The file's name, beside the config.
pub const FILE: &str = "boot-sound.wav";

/// The start's flags that count here: Windows' own start at sign-in (the `Run` value's, autostart.rs), and a start
/// again after a crash or an update, which is no boot.
pub const STARTUP: &str = "--startup";
pub const RESTARTED: &str = "--restarted";

/// Where the sound lies, if the config has a folder.
pub fn path() -> Option<PathBuf> {
    crate::config::dir().map(|d| d.join(FILE))
}

/// Whether the sound plays at this start: `mode` is bootSound (0 off, 1 every start, 2 only Windows' own).
pub fn wanted(mode: f64, startup: bool, restarted: bool, test: bool) -> bool {
    !test && !restarted && match mode.round() as i32 {
        1 => true,
        2 => startup,
        _ => false,
    }
}

/// A WAV's sound: its rate, its channels, and its samples, a frame after a frame, -1 to 1.
struct Sound {
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Reads a WAV file's bytes: PCM of 8, 16, 24 or 32 bits, or 32-bit floats, plain or in the extensible form.
fn read(bytes: &[u8]) -> Result<Sound, String> {
    if bytes.get(0..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("not a WAV file".into());
    }
    let (mut format, mut data) = (None, None);
    let mut at = 12;
    while let (Some(id), Some(size)) = (bytes.get(at..at + 4), u32_at(bytes, at + 4)) {
        let body = at + 8;
        let end = (body + size as usize).min(bytes.len());
        match id {
            b"fmt " => format = Some(&bytes[body..end]),
            b"data" => data = Some(&bytes[body..end]),
            _ => {}
        }
        // Chunks are padded to an even length.
        at = body + size as usize + (size as usize & 1);
    }
    let (format, data) = (format.ok_or("no format in it")?, data.ok_or("no sound in it")?);
    let short = || "its format is cut short".to_string();
    let mut tag = u16_at(format, 0).ok_or_else(short)?;
    let channels = u16_at(format, 2).ok_or_else(short)? as usize;
    let rate = u32_at(format, 4).ok_or_else(short)?;
    let bits = u16_at(format, 14).ok_or_else(short)?;
    if tag == 0xfffe {
        // The extensible form: the kind is the first word of its sub-format.
        tag = u16_at(format, 24).ok_or_else(short)?;
    }
    if channels == 0 || channels > 8 || !(8000..=192_000).contains(&rate) {
        return Err(format!("{channels} channels at {rate} Hz is nothing it can play"));
    }
    let width = bits as usize / 8;
    let sample: fn(&[u8]) -> f32 = match (tag, bits) {
        (1, 8) => |b| (b[0] as f32 - 128.0) / 128.0,
        (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (1, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
        (1, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        (3, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        _ => return Err(format!("its samples (kind {tag}, {bits} bits) are not PCM")),
    };
    Ok(Sound { rate, channels, samples: data.chunks_exact(width).map(sample).collect() })
}

/// The sound as stereo floats at `volume`, left and right in turn: one channel on both sides, two as they are, and of
/// more the first two with the third - the middle one, as Windows orders them - shared between them.
fn stereo(sound: &Sound, volume: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(sound.samples.len() / sound.channels * 2);
    for frame in sound.samples.chunks_exact(sound.channels) {
        let (left, right) = match frame {
            [one] => (*one, *one),
            [l, r] => (*l, *r),
            [l, r, middle, ..] => (l + 0.707 * middle, r + 0.707 * middle),
            [] => (0.0, 0.0),
        };
        out.extend([left, right].map(|side| (side * volume).clamp(-1.0, 1.0)));
    }
    out
}

/// The sound readied, waiting for its cue; dropped without one, it never plays.
pub struct Cue(mpsc::Sender<()>);

impl Cue {
    /// Plays it now; it returns at once.
    pub fn go(self) {
        let _ = self.0.send(());
    }
}

/// Whether the user's sound is there to play.
pub fn present() -> bool {
    path().is_some_and(|p| p.is_file())
}

/// Plays the user's sound now, at `volume`, as the panel's Play asks - unless it is playing already.
pub fn play_now(volume: f64) {
    if !PLAYING.load(Ordering::Relaxed) {
        prepare(volume).go();
    }
}

/// Reads the user's sound and readies it at `volume` (0 to 1) on a thread of its own, which plays it at the cue and
/// says on stderr how it went: what played, or why nothing did.
pub fn prepare(volume: f64) -> Cue {
    let (cue, wait) = mpsc::channel();
    let ready = move || {
        let say = |what: String| eprintln!("boot sound: {what}");
        let Some(path) = path() else { return say("no config folder".into()) };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return say(format!("none: no {FILE} beside the config")),
            Err(e) => return say(format!("{}: {e}", path.display())),
        };
        let sound = match read(&bytes) {
            Ok(s) => s,
            Err(e) => return say(format!("{}: {e}", path.display())),
        };
        drop(bytes);
        let volume = volume.clamp(0.0, 1.0) as f32;
        if volume <= 0.0 {
            return say("none: bootSoundVolume is 0".into());
        }
        let seconds = sound.samples.len() as f64 / sound.channels as f64 / sound.rate as f64;
        let samples = stereo(&sound, volume);
        drop(sound.samples);
        // The cue, or the app gone first.
        if wait.recv().is_err() {
            return;
        }
        if PLAYING.swap(true, Ordering::AcqRel) {
            return say("not again: it is playing".into());
        }
        say(format!("playing {FILE}, {seconds:.1} s at {} Hz, volume {volume}", sound.rate));
        if let Err(e) = play(&samples, sound.rate) {
            say(e);
        }
        PLAYING.store(false, Ordering::Release);
    };
    if let Err(e) = std::thread::Builder::new().name("boot sound".into()).spawn(ready) {
        eprintln!("boot sound: no thread for it: {e}");
    }
    Cue(cue)
}

/// Plays stereo floats at `rate` on the default output, and returns once they have been played.
#[cfg(windows)]
fn play(samples: &[f32], rate: u32) -> Result<(), String> {
    use std::time::{Duration, Instant};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadPowerThrottling, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_HIGHEST,
    };
    // Above the app's own priority, and out of its EcoQoS: speed matters to this thread.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let fast = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        SetThreadInformation(
            GetCurrentThread(),
            ThreadPowerThrottling,
            (&fast as *const THREAD_POWER_THROTTLING_STATE).cast(),
            size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
    let failed = |what: &str, e: windows::core::Error| format!("{what}: {e}");
    let frames = samples.len() / 2;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| failed("no audio", e))?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|e| failed("no output", e))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|e| failed("the output", e))?;
        // Stereo floats at the file's rate; the shared mode takes them to the output's own.
        let format = WAVEFORMATEX {
            wFormatTag: 3,
            nChannels: 2,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // A second of buffer, in 100 ns units.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 10_000_000, 0, &format, None).map_err(|e| failed("the output refused it", e))?;
        let render: IAudioRenderClient = client.GetService().map_err(|e| failed("the output", e))?;
        let room = client.GetBufferSize().map_err(|e| failed("the output", e))? as usize;
        let mut at = 0;
        let mut started = false;
        while at < frames {
            let padding = client.GetCurrentPadding().map_err(|e| failed("the output", e))? as usize;
            let n = room.saturating_sub(padding).min(frames - at);
            if n > 0 {
                let into = render.GetBuffer(n as u32).map_err(|e| failed("the output", e))?;
                std::ptr::copy_nonoverlapping(samples[at * 2..].as_ptr(), into.cast::<f32>(), n * 2);
                render.ReleaseBuffer(n as u32, 0).map_err(|e| failed("the output", e))?;
                at += n;
            }
            if !started {
                client.Start().map_err(|e| failed("the output", e))?;
                started = true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // What is in the buffer plays out, then the stream stops.
        let until = Instant::now() + Duration::from_secs(2);
        while client.GetCurrentPadding().is_ok_and(|p| p > 0) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = client.Stop();
    }
    Ok(())
}

#[cfg(not(windows))]
fn play(_samples: &[f32], _rate: u32) -> Result<(), String> {
    Err("Windows only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav(tag: u16, channels: u16, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&48000u32.to_le_bytes());
        out.extend_from_slice(&(48000 * channels as u32 * bits as u32 / 8).to_le_bytes());
        out.extend_from_slice(&(channels * bits / 8).to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    /// When it plays: never off, under a test or on a start again; every start, or only Windows' own.
    #[test]
    fn plays_when_asked() {
        assert!(!wanted(0.0, true, false, false) && wanted(1.0, false, false, false));
        assert!(!wanted(2.0, false, false, false) && wanted(2.0, true, false, false));
        assert!(!wanted(1.0, true, true, false) && !wanted(1.0, true, false, true));
    }

    /// A 16-bit stereo file comes back as it is at full volume, and halved at a half; one channel goes to both
    /// sides; floats are read; what is no WAV is refused.
    #[test]
    fn reads_and_scales() {
        let samples: [i16; 4] = [1000, -2000, 30000, -30000];
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let sound = read(&wav(1, 2, 16, &data)).expect("a WAV");
        assert_eq!((sound.rate, sound.channels, sound.samples.len()), (48000, 2, 4));
        let near = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
        let want: Vec<f32> = samples.iter().map(|&s| s as f32 / 32768.0).collect();
        assert!(near(&stereo(&sound, 1.0), &want));
        assert!(near(&stereo(&sound, 0.5), &want.iter().map(|s| s / 2.0).collect::<Vec<_>>()));
        let mono = read(&wav(1, 1, 16, &data[..4])).expect("one channel");
        assert!(near(&stereo(&mono, 1.0), &[want[0], want[0], want[1], want[1]]), "a frame of one channel becomes one of two");
        let floats: Vec<u8> = [0.5f32, -0.25].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert!(near(&stereo(&read(&wav(3, 2, 32, &floats)).expect("floats"), 1.0), &[0.5, -0.25]));
        assert!(read(b"not a wav at all").is_err() && read(&wav(85, 2, 16, &data)).is_err());
    }
}
