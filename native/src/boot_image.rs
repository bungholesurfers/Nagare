//! The boot logo's image of the user's own (Scene's Boot logo, bootLogoImage Yours): a PNG copied beside the config as
//! `boot-image.png` when it is chosen, read when the boot logo is next built, and played in the console's logo's place
//! by `raf::customised` - the scene, its light and its timing still the firmware's coldboot.raf. Nagare ships no image.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

use nagare_scene::raf::Image;

pub const FILE: &str = "boot-image.png";

/// Larger images are refused rather than read: the logo is drawn into 1024 x 512.
const MAX_SIDE: u32 = 8192;

/// Beside the config - or, for a test, where `NAGARE_BOOT_IMAGE` says.
pub fn path() -> Option<PathBuf> {
    std::env::var_os("NAGARE_BOOT_IMAGE").map(PathBuf::from).or_else(|| crate::config::dir().map(|d| d.join(FILE)))
}

pub fn present() -> bool {
    path().is_some_and(|p| p.is_file())
}

/// The image's size, for the panel, and when it was last written, which tells a new one from the one read.
pub fn stamp() -> Option<std::time::SystemTime> {
    path().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok())
}

/// The image beside the config, decoded: RGBA, straight alpha.
pub fn load() -> Result<Image, String> {
    let p = path().ok_or("no config folder")?;
    decode(&std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?)
}

fn decode(bytes: &[u8]) -> Result<Image, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(|e| format!("not a PNG: {e}"))?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(format!("{w} x {h}: up to {MAX_SIDE} on a side"));
    }
    let mut buf = vec![0; reader.output_buffer_size().ok_or("too large")?];
    let info = reader.next_frame(&mut buf).map_err(|e| format!("a broken PNG: {e}"))?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::GrayscaleAlpha => buf[..info.buffer_size()].as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => return Err(format!("{other:?} pixels")),
    };
    Ok(Image { width: info.width as usize, height: info.height as usize, rgba })
}

/// Copies `from` beside the config as the boot image, once it reads as a PNG.
pub fn import(from: &Path) -> Result<(), String> {
    let bytes = std::fs::read(from).map_err(|e| format!("{}: {e}", from.display()))?;
    decode(&bytes)?;
    let to = path().ok_or("no config folder")?;
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&to, bytes).map_err(|e| format!("{}: {e}", to.display()))
}

/// Deletes the copy: the panel's Remove.
pub fn remove() {
    if let Some(p) = path().filter(|p| p.is_file()) {
        if let Err(e) = std::fs::remove_file(&p) {
            eprintln!("boot image: {}: {e}", p.display());
        }
    }
}

/// Windows' own file picker, on a thread of its own: what it returns arrives on the receiver (None if cancelled).
pub fn pick() -> Receiver<Option<PathBuf>> {
    let (tx, rx) = channel();
    let _ = std::thread::Builder::new().name("boot image picker".into()).spawn(move || {
        let _ = tx.send(pick_file());
    });
    rx
}

#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM).ok()?;
        let filters = [COMDLG_FILTERSPEC { pszName: w!("PNG image"), pszSpec: w!("*.png") }];
        dialog.SetFileTypes(&filters).ok()?;
        dialog.SetTitle(w!("Choose your boot logo")).ok()?;
        dialog.SetOkButtonLabel(w!("Use this image")).ok()?;
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    None
}
