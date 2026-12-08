//! The user's own firmware: what Nagare reads, at run time, from the system software they have installed in RPCS3 -
//! never from the repository or the installer, which hold none of it.
//!
//! Only installed files are read: RPCS3 decrypts the update as it installs it, and `dev_flash`'s resources are plain
//! files from then on. Nagare holds no keys and decrypts nothing. What it takes so far:
//! - `vsh/resource/qgl/lines.qrc`'s 24 month textures (`textures/month_bg/{rgb,night}/01..12.dds`, 64 x 32 BGRA, five
//!   mips), which the backdrop draws in place of their cubic fits (`months.rs`) while `firmwareMonths` is on;
//! - its `particles/proc_iridescent.tga`, the sparkles' rainbow, in place of the texture `particles.rs` builds from a
//!   palette fitted to it (19 levels of 255 off, rms), while `firmwareIridescent` is on and the palette is the default.
//!   (Its `textures/TGA/freslut1.tga`, the wave's rim light, is left alone: the fit is within 0.6 levels of it, rms.)
//! - `data/font`'s Rodin, the XMB's own typeface (`SCE-PS3-RD-*`), in regular, bold and light, each with its LATIN2
//!   for the rest of Latin: the panel, the epilepsy warning and the benchmark are set in it while `firmwareFonts` is
//!   on (`font_family`). It is licensed to Sony, so it stays the user's own: read here, never handed on.
//! - `vsh/resource/coldboot.raf`, the boot logo - its scene, its textures and its script - which `raf.rs` plays over
//!   the XMB's start as the console does, while `firmwareBootLogo` is on (`Active::boot_logo`). Its script is run
//!   through once as the firmware is read, so that one the player cannot play is left out then.
//!
//! The app copies what it reads (`USED`, `import`) out of the user's RPCS3 into a folder of its own, in the firmware's
//! own layout, and reads it from there. `find` looks where RPCS3 is usually unpacked or installed; `open` takes an
//! RPCS3 folder, a `dev_flash` or anything inside one. The renderers follow `active`, which the front-end sets; under `--test` nothing sets it, so the shots
//! never depend on a firmware.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A month texture's size: the backdrop's buffer's.
pub const MONTH_W: usize = 64;
pub const MONTH_H: usize = 32;

/// The 24 month textures, RGBA8, rows in the file's order: the first at v 0, the bottom of the screen, where the
/// console's program puts it.
pub struct Months {
    pub day: Vec<Vec<u8>>,
    pub night: Vec<Vec<u8>>,
}

/// What the renderers take from a firmware.
pub struct Assets {
    pub months: Months,
    /// proc_iridescent.tga, 128 x 128 RGBA, its rows in the file's order: `particles::iridescent_texels`' layout.
    pub iridescent: Vec<u8>,
    /// Rodin's files, by name, those the firmware has.
    pub fonts: Vec<(&'static str, Arc<Vec<u8>>)>,
    /// system_plugin.rco's sounds, by label (`snd_cursor`, `snd_system_ok`...), if it has them.
    pub sounds: Vec<(String, Arc<Sound>)>,
    /// The XMB's play symbol, audioplayer_plugin.rco's `tex_cp_play`: a light grey gradient, its shape in the alpha.
    pub play_icon: Option<Image>,
    /// The boot logo, coldboot.raf, read and found playable.
    pub boot_logo: Option<Arc<crate::raf::Raf>>,
}

/// One of the XMB's sounds, decoded: its rate, and its frames as stereo floats, left and right in turn.
pub struct Sound {
    pub rate: u32,
    pub stereo: Vec<f32>,
}

impl Assets {
    /// The sound labelled `label`, if the firmware has it.
    pub fn sound(&self, label: &str) -> Option<Arc<Sound>> {
        self.sounds.iter().find(|(l, _)| l == label).map(|(_, s)| s.clone())
    }
}

/// A firmware found and read.
pub struct Firmware {
    pub dev_flash: PathBuf,
    /// The system software's version as `vsh/etc/version.txt` gives it ("4.93"), if it does.
    pub version: Option<String>,
    pub assets: Arc<Assets>,
}

/// The files Nagare reads, by their path in `dev_flash`: what `import` copies, and nothing more.
pub const USED: &[&str] = &[
    "vsh/etc/version.txt",
    "vsh/resource/qgl/lines.qrc",
    "data/font/SCE-PS3-RD-R-LATIN.TTF",
    "data/font/SCE-PS3-RD-R-LATIN2.TTF",
    "data/font/SCE-PS3-RD-B-LATIN.TTF",
    "data/font/SCE-PS3-RD-B-LATIN2.TTF",
    "data/font/SCE-PS3-RD-L-LATIN.TTF",
    "data/font/SCE-PS3-RD-L-LATIN2.TTF",
    "vsh/resource/system_plugin.rco",
    "vsh/resource/audioplayer_plugin.rco",
    "vsh/resource/coldboot.raf",
];

/// Whether a file of `USED` may be missing: all but `lines.qrc`, which a firmware has to have.
fn optional(rel: &str) -> bool {
    !rel.ends_with("lines.qrc")
}

/// Rodin's weights, as Nagare uses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Bold,
    Light,
}

impl Weight {
    const ALL: [Weight; 3] = [Weight::Regular, Weight::Bold, Weight::Light];

    /// Its files in `data/font`: the Latin, then LATIN2 for the rest of it.
    fn files(self) -> [&'static str; 2] {
        match self {
            Weight::Regular => ["SCE-PS3-RD-R-LATIN.TTF", "SCE-PS3-RD-R-LATIN2.TTF"],
            Weight::Bold => ["SCE-PS3-RD-B-LATIN.TTF", "SCE-PS3-RD-B-LATIN2.TTF"],
            Weight::Light => ["SCE-PS3-RD-L-LATIN.TTF", "SCE-PS3-RD-L-LATIN2.TTF"],
        }
    }

    /// Its family's name in egui.
    pub fn family(self) -> &'static str {
        match self {
            Weight::Regular => "Rodin",
            Weight::Bold => "Rodin Bold",
            Weight::Light => "Rodin Light",
        }
    }
}

/// Copies the files Nagare reads (`USED`) from the firmware at `from` into `to`/dev_flash, in their own folders: a
/// file is written only where it is missing or differs, through a temporary file renamed over it. The `dev_flash`
/// copied from.
pub fn import(from: &Path, to: &Path) -> Result<PathBuf, String> {
    let dev_flash = resolve(from).ok_or_else(|| format!("no dev_flash with the system software installed at {}", from.display()))?;
    let mut files = Vec::new();
    for rel in USED {
        let src = dev_flash.join(rel);
        match std::fs::read(&src) {
            Ok(b) => files.push((rel.to_string(), b)),
            // All but lines.qrc are for what can do without them.
            Err(_) if optional(rel) => {}
            Err(e) => return Err(format!("{}: {e}", src.display())),
        }
    }
    import_files(&files, to)?;
    Ok(dev_flash)
}

/// Writes `files` - by their path under dev_flash, as an update file gives them - into the copy at `to`, each only
/// where it differs, and takes away the files of `USED` they leave out, so that the copy is all of one version.
pub fn import_files(files: &[(String, Vec<u8>)], to: &Path) -> Result<(), String> {
    for rel in USED.iter().filter(|r| !optional(r)) {
        if !files.iter().any(|(f, _)| f == rel) {
            return Err(format!("no {rel} in it"));
        }
    }
    for rel in USED {
        let dst = to.join("dev_flash").join(rel);
        let Some((_, bytes)) = files.iter().find(|(f, _)| f == rel) else {
            if dst.is_file() {
                std::fs::remove_file(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
            }
            continue;
        };
        if std::fs::read(&dst).is_ok_and(|have| have == *bytes) {
            continue;
        }
        let dir = dst.parent().unwrap();
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let tmp = dst.with_extension("part");
        std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, &dst)).map_err(|e| format!("{}: {e}", dst.display()))?;
    }
    Ok(())
}

/// Whether the copy at `to` holds every file of `USED`.
pub fn complete(to: &Path) -> bool {
    USED.iter().all(|rel| to.join("dev_flash").join(rel).is_file())
}

/// Opens the firmware at `path`: an RPCS3 folder, a `dev_flash`, or a folder inside one.
pub fn open(path: &Path) -> Result<Firmware, String> {
    let dev_flash = resolve(path).ok_or_else(|| format!("no dev_flash with the system software installed at {}", path.display()))?;
    let version = std::fs::read_to_string(dev_flash.join("vsh/etc/version.txt")).ok().and_then(|t| version_of(&t));
    let lines = dev_flash.join("vsh/resource/qgl/lines.qrc");
    let bytes = std::fs::read(&lines).map_err(|e| format!("{}: {e}", lines.display()))?;
    let mut assets = assets(&bytes).map_err(|e| format!("lines.qrc: {e}"))?;
    for name in Weight::ALL.iter().flat_map(|w| w.files()) {
        if let Ok(bytes) = std::fs::read(dev_flash.join("data/font").join(name)) {
            assets.fonts.push((name, Arc::new(bytes)));
        }
    }
    // The interface's sounds: what they lack, the firmware does without.
    if let Ok(bytes) = std::fs::read(dev_flash.join("vsh/resource/system_plugin.rco")) {
        match rco_sounds(&bytes) {
            Ok(sounds) => assets.sounds = sounds,
            Err(e) => eprintln!("firmware: system_plugin.rco: {e}"),
        }
    }
    if let Ok(bytes) = std::fs::read(dev_flash.join("vsh/resource/audioplayer_plugin.rco")) {
        match rco_image(&bytes, "tex_cp_play") {
            Ok(icon) => assets.play_icon = icon,
            Err(e) => eprintln!("firmware: audioplayer_plugin.rco: {e}"),
        }
    }
    if let Ok(bytes) = std::fs::read(dev_flash.join("vsh/resource/coldboot.raf")) {
        match boot_logo(&bytes) {
            Ok(raf) => assets.boot_logo = Some(raf),
            Err(e) => eprintln!("firmware: coldboot.raf: {e}"),
        }
    }
    Ok(Firmware { dev_flash, version, assets: Arc::new(assets) })
}

/// coldboot.raf read, and its script played to its end once, on an HD output: what the player cannot do shows now.
fn boot_logo(raw: &[u8]) -> Result<Arc<crate::raf::Raf>, String> {
    let raf = Arc::new(crate::raf::read(raw)?);
    let mut player = crate::raf::Player::new(raf.clone(), [1920.0, 1080.0], 16.0 / 9.0)?;
    let mut t = 0.0;
    while player.playing(t) && t < 60.0 {
        player.frame(t, 1920, 1080)?;
        t += 0.25;
    }
    Ok(raf)
}

/// The `dev_flash` that `path` is, holds, or lies in, with the system software installed in it.
pub fn resolve(path: &Path) -> Option<PathBuf> {
    let installed = |d: &Path| d.join("vsh/resource/qgl/lines.qrc").is_file();
    if installed(&path.join("dev_flash")) {
        return Some(path.join("dev_flash"));
    }
    if let Some(d) = vfs_dev_flash(path).filter(|d| installed(d)) {
        return Some(d);
    }
    path.ancestors().find(|a| installed(a)).map(Path::to_path_buf)
}

/// Where an RPCS3 folder's `config/vfs.yml` puts `dev_flash`, when it moves it.
fn vfs_dev_flash(rpcs3: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(rpcs3.join("config/vfs.yml")).ok()?;
    let line = text.lines().find_map(|l| l.trim().strip_prefix("/dev_flash/:"))?;
    let value = line.trim().trim_matches('"');
    let value = value.replace("$(EmulatorDir)", &format!("{}/", rpcs3.display()));
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// "release:04.9300:" as "4.93".
fn version_of(text: &str) -> Option<String> {
    let v = text.lines().find_map(|l| l.strip_prefix("release:"))?.trim_end_matches(':');
    let (major, minor) = v.split_once('.')?;
    let major: u32 = major.parse().ok()?;
    Some(format!("{major}.{}", minor.get(..2)?))
}

/// Looks for an installed firmware where RPCS3 is usually kept: unpacked into the user's own folders, installed for
/// them or for everyone, through Scoop, or in its config folder on Linux and macOS. A few folders deep, reading names
/// only; the first found.
pub fn find() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut roots: Vec<(PathBuf, usize)> = Vec::new();
    if let Some(home) = env("USERPROFILE").or_else(|| env("HOME")) {
        for (sub, depth) in [
            ("scoop/apps/rpcs3/current", 0),
            (".config/rpcs3", 0),
            (".var/app/net.rpcs3.RPCS3/config/rpcs3", 0),
            ("Library/Application Support/rpcs3", 0),
            ("Desktop", 3),
            ("OneDrive/Desktop", 3),
            ("Downloads", 3),
            ("Documents", 3),
            ("Games", 3),
            ("", 2),
        ] {
            roots.push((home.join(sub), depth));
        }
    }
    for k in ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(p) = env(k) {
            roots.push((if k == "LOCALAPPDATA" { p.join("Programs") } else { p }, 2));
        }
    }
    if cfg!(windows) {
        for drive in ["C:/", "D:/", "E:/"] {
            roots.push((PathBuf::from(drive), 2));
        }
    }
    roots.into_iter().find_map(|(root, depth)| search(&root, depth, &mut 4000))
}

/// A `dev_flash` with the system software in it, at `dir` or up to `depth` folders below it, reading at most `budget`
/// entries.
fn search(dir: &Path, depth: usize, budget: &mut usize) -> Option<PathBuf> {
    if let Some(d) = resolve_here(dir) {
        return Some(d);
    }
    if depth == 0 || *budget == 0 {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    let mut dirs = Vec::new();
    for e in entries.flatten() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let name = e.file_name();
        let name = name.to_string_lossy();
        // Nothing RPCS3 would be in, and what would take long to read.
        if name.starts_with('.') || name.starts_with('$') || ["Windows", "AppData", "node_modules", "target", "System Volume Information"].contains(&name.as_ref()) {
            continue;
        }
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            dirs.push(e.path());
        }
    }
    // Folders that name RPCS3 first.
    dirs.sort_by_key(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("rpcs3")));
    dirs.into_iter().find_map(|d| search(&d, depth - 1, budget))
}

/// `resolve`, but only for a folder that is RPCS3's or a `dev_flash` itself, not one inside it.
fn resolve_here(dir: &Path) -> Option<PathBuf> {
    let installed = |d: &Path| d.join("vsh/resource/qgl/lines.qrc").is_file();
    if dir.file_name().is_some_and(|n| n == "dev_flash") && installed(dir) {
        return Some(dir.to_path_buf());
    }
    if installed(&dir.join("dev_flash")) {
        return Some(dir.join("dev_flash"));
    }
    vfs_dev_flash(dir).filter(|d| installed(d))
}

/// What the renderers take out of `lines.qrc`'s bytes.
pub fn assets(qrc: &[u8]) -> Result<Assets, String> {
    let data = inflate(qrc)?;
    let files = qrc_files(&data)?;
    let file = |name: &str| files.iter().find(|(n, _)| *n == name).map(|(_, b)| *b).ok_or_else(|| format!("no {name} in it"));
    let month = |kind: &str, m: usize| -> Result<Vec<u8>, String> {
        let name = format!("textures/month_bg/{kind}/{m:02}.dds");
        dds_rgba(file(&name)?).map_err(|e| format!("{name}: {e}"))
    };
    let mut months = Months { day: Vec::with_capacity(12), night: Vec::with_capacity(12) };
    for m in 1..=12 {
        months.day.push(month("rgb", m)?);
        months.night.push(month("night", m)?);
    }
    let name = "particles/proc_iridescent.tga";
    let iridescent = tga_rgba(file(name)?, IRIDESCENT_SIZE).map_err(|e| format!("{name}: {e}"))?;
    Ok(Assets { months, iridescent, fonts: Vec::new(), sounds: Vec::new(), play_icon: None, boot_logo: None })
}

/// An .rco, the XMB's resource container: `tools/re/rco.py`'s reading, whose docstring has the layout. The header's
/// words name the tables, packed into one zlib stream that counts as if it lay unpacked after the header; images and
/// sounds lie outside it, at file offsets.
struct Rco<'a> {
    raw: &'a [u8],
    tab: std::borrow::Cow<'a, [u8]>,
}

impl<'a> Rco<'a> {
    const HEADER: usize = 0xa4;
    const ENTRY: usize = 0x28;
    /// The longest label read: the XMB's are short names.
    const LABEL: usize = 256;

    fn open(raw: &'a [u8]) -> Result<Self, String> {
        if raw.get(..4) != Some(b"FRP\0".as_slice()) {
            return Err("not an .rco".into());
        }
        let tab = match be32(raw, 12)? >> 4 {
            0 => raw.into(),
            1 => {
                let packed = be32(raw, Self::HEADER)? as usize;
                let unpacked = be32(raw, Self::HEADER + 4)? as usize;
                let body = raw.get(Self::HEADER + 12..Self::HEADER + 12 + packed).ok_or("cut short")?;
                let body = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(body, unpacked.min(INFLATED_MAX)).map_err(|e| format!("its tables do not inflate: {e:?}"))?;
                let mut t = raw[..Self::HEADER].to_vec();
                t.extend(body);
                t.into()
            }
            c => return Err(format!("compression {c} is not handled")),
        };
        Ok(Rco { raw, tab })
    }

    /// The header's word `i`.
    fn word(&self, i: usize) -> Result<u32, String> {
        be32(self.raw, 4 * i)
    }

    /// A word of the tables.
    fn at(&self, off: usize) -> Result<u32, String> {
        be32(&self.tab, off)
    }

    /// The entries of the table the header's word `table` names (7 the sounds, 9 the images): each one's label and
    /// where its data begins in the tables.
    fn entries(&self, table: usize) -> Result<Vec<(String, usize)>, String> {
        let table = self.word(table)?;
        if table == u32::MAX {
            return Ok(Vec::new());
        }
        let table = table as usize;
        let labels = self.word(16)? as usize;
        let (size, count) = (self.at(table + 12)? as usize, self.at(table + 16)? as usize);
        // No more entries than the tables hold, whatever the count claims, and no label longer than a name.
        let count = count.min(self.tab.len() / Self::ENTRY);
        let mut out = Vec::with_capacity(count);
        let mut child = table + size;
        for _ in 0..count {
            let s = self.tab.get(labels + self.at(child + 4)? as usize..).ok_or("cut short")?;
            let end = s.iter().take(Self::LABEL).position(|&b| b == 0).ok_or("an unended label")?;
            out.push((String::from_utf8_lossy(&s[..end]).into_owned(), child + Self::ENTRY));
            let next = self.at(child + 20)? as usize;
            if next == 0 {
                break;
            }
            child += next;
        }
        Ok(out)
    }

    /// The bytes at `start` of `len` in the data the header's word `base` names (32 the images', 34 the sounds').
    fn data(&self, base: usize, start: usize, len: usize) -> Result<&'a [u8], String> {
        let base = self.word(base)? as usize;
        self.raw.get(base + start..base + start + len).ok_or_else(|| "cut short".to_string())
    }
}

/// The sounds of an .rco, by label. Each is one or two channels, each a whole VAGp file in the sound data.
pub fn rco_sounds(raw: &[u8]) -> Result<Vec<(String, Arc<Sound>)>, String> {
    let rco = Rco::open(raw)?;
    let mut out = Vec::new();
    for (name, d) in rco.entries(7)? {
        let Some(&[f0, f1, channels]) = rco.tab.get(d..d + 3) else {
            return Err(format!("{name}: cut short"));
        };
        let (format, channels) = (u16::from_be_bytes([f0, f1]), channels as usize);
        if format != 1 || !(1..=2).contains(&channels) {
            continue;
        }
        let mut decoded = Vec::with_capacity(channels);
        for c in 0..channels {
            let (len, start) = (rco.at(d + 12 + 8 * c)? as usize, rco.at(d + 16 + 8 * c)? as usize);
            let bytes = rco.data(34, start, len).map_err(|e| format!("{name}: {e}"))?;
            decoded.push(vag(bytes).map_err(|e| format!("{name}: {e}"))?);
        }
        let rate = decoded[0].0;
        let frames = decoded.iter().map(|(_, s)| s.len()).min().unwrap_or(0);
        let side = |c: usize, i: usize| decoded[c.min(channels - 1)].1[i] as f32 / 32768.0;
        let stereo = (0..frames).flat_map(|i| [side(0, i), side(1, i)]).collect();
        out.push((name, Arc::new(Sound { rate, stereo })));
    }
    Ok(out)
}

/// An image of the firmware's, RGBA8, its rows top first.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The image labelled `label` in an .rco, if it has it: a GIM, packed with zlib or not. Its entry gives the format
/// (5 GIM), the packing (1 zlib), its size in the file and offset in the image data, and, packed, its unpacked size.
pub fn rco_image(raw: &[u8], label: &str) -> Result<Option<Image>, String> {
    let rco = Rco::open(raw)?;
    let Some((_, d)) = rco.entries(9)?.into_iter().find(|(n, _)| n == label) else { return Ok(None) };
    let Some(&[f0, f1, _, packed]) = rco.tab.get(d..d + 4) else {
        return Err(format!("{label}: cut short"));
    };
    let format = u16::from_be_bytes([f0, f1]);
    if format != 5 {
        return Err(format!("{label}: format {format}, not a GIM"));
    }
    let (len, start) = (rco.at(d + 4)? as usize, rco.at(d + 8)? as usize);
    let bytes = rco.data(32, start, len)?;
    let gim_bytes = if packed == 1 {
        let size = rco.at(d + 16)? as usize;
        std::borrow::Cow::Owned(miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(bytes, size.min(INFLATED_MAX)).map_err(|e| format!("{label}: does not inflate: {e:?}"))?)
    } else {
        std::borrow::Cow::Borrowed(bytes)
    };
    gim(&gim_bytes).map(Some).map_err(|e| format!("{label}: {e}"))
}

/// A GIM, the PS3's big-endian one: a 16-byte signature, then blocks of (u16 type, u16, u32 size, u32, u32 offset of
/// its data): 2 the file and 3 a picture hold others, 4 an image. The image's header gives its format (3 RGBA8888, the
/// only one read here), pixel order (0 plain rows, not swizzled), width and height, and where its pixels start; its
/// rows are padded to 16 bytes.
fn gim(b: &[u8]) -> Result<Image, String> {
    if b.get(..4) != Some(b".GIM".as_slice()) {
        return Err("not a big-endian GIM".into());
    }
    let u16_at = |at: usize| b.get(at..at + 2).map(|s| u16::from_be_bytes([s[0], s[1]]) as usize).ok_or_else(|| "cut short".to_string());
    let mut off = 0x10;
    let image = loop {
        let (kind, size, data) = (u16_at(off)?, be32(b, off + 4)? as usize, be32(b, off + 12)? as usize);
        match kind {
            4 => break off + data,
            // A block's data lies past its 16-byte header, or the walk would stand still.
            2 | 3 if data >= 0x10 => off += data,
            2 | 3 => return Err("a block whose data does not follow it".into()),
            _ if size > 0 => off += size,
            _ => return Err("no image in it".into()),
        }
    };
    let (format, order, width, height) = (u16_at(image + 4)?, u16_at(image + 6)?, u16_at(image + 8)?, u16_at(image + 10)?);
    if format != 3 || order != 0 {
        return Err(format!("format {format}, order {order}: only plain RGBA8888 is read"));
    }
    let pixels = image + be32(b, image + 0x1c)? as usize;
    let pitch = (width * 4).div_ceil(16) * 16;
    // The rows are all there before room is made for them.
    let rows = height.checked_sub(1).map_or(0, |last| last * pitch + width * 4);
    if pixels.checked_add(rows).is_none_or(|end| end > b.len()) {
        return Err("its pixels are cut short".into());
    }
    let mut rgba = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        rgba.extend_from_slice(b.get(pixels + y * pitch..pixels + y * pitch + width * 4).ok_or("cut short")?);
    }
    Ok(Image { width, height, rgba })
}

/// A VAGp file, Sony's ADPCM: its rate and samples. After a 0x30-byte header (the data's size at 0x0c, the rate at
/// 0x10, big-endian), 16-byte frames of 28 samples: a byte of predictor (high nibble) and shift (low), a byte of
/// flags (1 the last frame, 7 past the end), and 14 bytes of 4-bit residues, the low nibble first.
fn vag(b: &[u8]) -> Result<(u32, Vec<i16>), String> {
    // The predictors' weights, in 64ths of the last two samples.
    const WEIGHTS: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];
    if b.get(..4) != Some(b"VAGp".as_slice()) {
        return Err("not a VAGp".into());
    }
    let (size, rate) = (be32(b, 0x0c)? as usize, be32(b, 0x10)?);
    let data = b.get(0x30..).ok_or("cut short")?;
    let data = &data[..size.min(data.len())];
    let (mut h1, mut h2) = (0i32, 0i32);
    let mut out = Vec::with_capacity(data.len() / 16 * 28);
    for frame in data.as_chunks::<16>().0 {
        let (weights, shift, flags) = (WEIGHTS[((frame[0] >> 4) as usize).min(4)], frame[0] & 0xf, frame[1]);
        if flags == 7 {
            break;
        }
        for i in 0..28 {
            let byte = frame[2 + i / 2];
            let nibble = if i % 2 == 0 { byte & 0xf } else { byte >> 4 };
            let residue = (((nibble as u16) << 12) as i16 as i32) >> shift;
            let v = (residue + ((h1 * weights.0 + h2 * weights.1 + 32) >> 6)).clamp(-32768, 32767);
            (h2, h1) = (h1, v);
            out.push(v as i16);
        }
        if flags & 1 != 0 {
            break;
        }
    }
    Ok((rate, out))
}

/// The iridescent texture's size.
const IRIDESCENT_SIZE: usize = 128;

/// An uncompressed TGA of 24 or 32 bits, `size` x `size`, as RGBA8, its rows in the file's order (bottom first, as TGA
/// keeps them unless its descriptor says otherwise; Nagare's texture keeps the same order).
fn tga_rgba(b: &[u8], size: usize) -> Result<Vec<u8>, String> {
    let at = |i: usize| b.get(i).copied().ok_or("cut short");
    let (id, kind) = (at(0)? as usize, at(2)?);
    let (w, h) = (u16::from_le_bytes([at(12)?, at(13)?]) as usize, u16::from_le_bytes([at(14)?, at(15)?]) as usize);
    let bytes = at(16)? as usize / 8;
    if kind != 2 || (w, h) != (size, size) || !(3..=4).contains(&bytes) {
        return Err(format!("a {w} x {h} TGA of kind {kind} at {} bits, not {size} x {size} truecolour", bytes * 8));
    }
    let px = b.get(18 + id..18 + id + w * h * bytes).ok_or("its texels are cut short")?;
    let mut out = Vec::with_capacity(w * h * 4);
    for t in px.chunks_exact(bytes) {
        // TGA keeps blue, green, red. The texture is read as opaque, as Nagare's own.
        out.extend([t[2], t[1], t[0], 255]);
    }
    Ok(out)
}

/// The most any of the firmware's zlib streams is let inflate to, whatever its header claims: many times the largest
/// real one, so that a damaged file cannot ask for gigabytes.
pub(crate) const INFLATED_MAX: usize = 32 << 20;

/// A QRC container's QRCF: 'QRCC', the inflated size and a zlib stream, or a bare QRCF.
fn inflate(raw: &[u8]) -> Result<std::borrow::Cow<'_, [u8]>, String> {
    match raw.get(..4) {
        Some(b"QRCF") => Ok(raw.into()),
        Some(b"QRCC") => {
            let size = be32(raw, 4)? as usize;
            if size > INFLATED_MAX {
                return Err(format!("it claims to inflate to {size} bytes"));
            }
            let data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&raw[8..], size).map_err(|e| format!("its stream does not inflate: {e:?}"))?;
            if data.len() != size {
                return Err(format!("it inflates to {} bytes, not {size}", data.len()));
            }
            Ok(data.into())
        }
        _ => Err("not a QRC container".into()),
    }
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| "cut short".to_string())
}

/// A QRCF's files, by id: `tools/re/qrc.py`'s reading. The header gives the element tree, the id strings and the key
/// strings, and the data section; each element is seven words (tag, attribute count, parent, previous, next, first
/// child, last child) and 16-byte attributes (key, value type, two values). A `file` element's `id` is a string (type
/// 7, after a word in the id strings) and its `src` a blob (type 6, an offset and a size in the data section).
fn qrc_files(d: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    if d.get(..4) != Some(b"QRCF") {
        return Err("no QRCF in it".into());
    }
    let field = |i: usize| be32(d, 4 + 4 * i).map(|v| v as usize);
    let (tree, ids, keys, data) = (field(1)?, field(3)?, field(5)?, field(11)?);
    let cstr = |at: usize| -> Result<&str, String> {
        let rest = d.get(at..).ok_or("a string beyond the end")?;
        let end = rest.iter().position(|&b| b == 0).ok_or("an unterminated string")?;
        std::str::from_utf8(&rest[..end]).map_err(|_| "a string that is not text".to_string())
    };
    const NONE: usize = 0xffff_ffff;
    let mut out = Vec::new();
    let mut stack = vec![0usize];
    let mut seen = 0;
    while let Some(off) = stack.pop() {
        seen += 1;
        if seen > 100_000 {
            return Err("its element tree loops".into());
        }
        let base = tree + off;
        let w = |i: usize| be32(d, base + 4 * i).map(|v| v as usize);
        let (tag, count, next, first) = (w(0)?, w(1)?, w(4)?, w(5)?);
        if next != NONE {
            stack.push(next);
        }
        if first != NONE {
            stack.push(first);
        }
        if cstr(keys + tag)? != "file" {
            continue;
        }
        let (mut id, mut src) = (None, None);
        for a in 0..count {
            let at = base + 28 + 16 * a;
            let (key, kind, v0, v1) = (be32(d, at)? as usize, be32(d, at + 4)?, be32(d, at + 8)? as usize, be32(d, at + 12)? as usize);
            match (cstr(keys + key)?, kind) {
                ("id", 7) => id = Some(cstr(ids + v0 + 4)?.to_string()),
                ("src", 6) => src = Some(d.get(data + v0..data + v0 + v1).ok_or("a file beyond the end")?),
                _ => {}
            }
        }
        if let (Some(id), Some(src)) = (id, src) {
            out.push((id, src));
        }
    }
    Ok(out)
}

/// A 64 x 32 DDS of 32-bit texels, as RGBA8: its first mip, each channel taken out by the format's masks.
fn dds_rgba(b: &[u8]) -> Result<Vec<u8>, String> {
    let le = |at: usize| b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or("cut short");
    if b.get(..4) != Some(b"DDS ") {
        return Err("not a DDS".into());
    }
    let (h, w, bits) = (le(12)? as usize, le(16)? as usize, le(88)?);
    if (w, h) != (MONTH_W, MONTH_H) || bits != 32 {
        return Err(format!("{w} x {h} at {bits} bits, not 64 x 32 at 32"));
    }
    let masks = [le(92)?, le(96)?, le(100)?, le(104)?];
    let texels = b.get(128..128 + w * h * 4).ok_or("its texels are cut short")?;
    let channel = |p: u32, mask: u32| if mask == 0 { 255 } else { ((p & mask) >> mask.trailing_zeros()) as u8 };
    let mut out = Vec::with_capacity(w * h * 4);
    for t in texels.as_chunks::<4>().0 {
        let p = u32::from_le_bytes(*t);
        out.extend(masks.map(|m| channel(p, m)));
    }
    Ok(out)
}

/// What the renderers draw from a firmware: its assets, and which of them the settings have on.
#[derive(Clone)]
pub struct Active {
    pub assets: Arc<Assets>,
    pub months: bool,
    pub iridescent: bool,
    pub fonts: bool,
    pub boot_logo: bool,
}

impl Active {
    pub fn months(&self) -> Option<&Months> {
        self.months.then_some(&self.assets.months)
    }
    pub fn iridescent(&self) -> Option<&[u8]> {
        self.iridescent.then_some(self.assets.iridescent.as_slice())
    }
    pub fn boot_logo(&self) -> Option<&Arc<crate::raf::Raf>> {
        self.assets.boot_logo.as_ref().filter(|_| self.boot_logo)
    }
}

/// What the renderers draw from, set by the front-end, and a count that moves with each change.
static ACTIVE: Mutex<(u64, Option<Active>)> = Mutex::new((0, None));

/// Has the renderers draw from `active` (None: from Nagare's own fits).
pub fn set_active(active: Option<Active>) {
    let mut a = ACTIVE.lock().unwrap();
    let same = match (&a.1, &active) {
        (Some(x), Some(y)) => Arc::ptr_eq(&x.assets, &y.assets) && x.months == y.months && x.iridescent == y.iridescent && x.fonts == y.fonts && x.boot_logo == y.boot_logo,
        (None, None) => true,
        _ => false,
    };
    if !same {
        a.0 += 1;
        a.1 = active;
    }
}

/// What to draw from, and the count of changes, for a renderer to tell when to take it in again.
pub fn active() -> (u64, Option<Active>) {
    let a = ACTIVE.lock().unwrap();
    (a.0, a.1.clone())
}

/// Rodin at `weight`, as a font family of `ctx`'s, while the firmware's fonts are on and it has that weight: added to
/// `ctx` the first time, with egui's own fonts behind it for what Rodin lacks (symbols, emoji). None otherwise - and
/// on the frame it is added, which egui takes in at its next pass - for the caller's own font.
pub fn font_family(ctx: &egui::Context, weight: Weight) -> Option<egui::FontFamily> {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    let active = active().1.filter(|a| a.fonts)?;
    let files = weight.files();
    let first = active.assets.fonts.iter().find(|(n, _)| *n == files[0])?;
    let family = egui::FontFamily::Name(weight.family().into());
    // Once for each context and each firmware read.
    let id = egui::Id::unique(format!("firmware font {weight:?} {}", Arc::as_ptr(&first.1) as usize));
    if ctx.data(|d| d.get_temp::<bool>(id)).is_some() {
        return Some(family);
    }
    let into = |priority| vec![InsertFontFamily { family: family.clone(), priority }];
    // The Latin first, then LATIN2, then egui's own, in that order.
    let tag = Arc::as_ptr(&first.1) as usize;
    for name in files.iter().rev() {
        if let Some((_, bytes)) = active.assets.fonts.iter().find(|(n, _)| n == name) {
            ctx.add_font(FontInsert::new(&format!("{name}-{tag}"), egui::FontData::from_owned(bytes.to_vec()), into(FontPriority::Highest)));
        }
    }
    let defaults = egui::FontDefinitions::default();
    for name in defaults.families.get(&egui::FontFamily::Proportional).into_iter().flatten() {
        if let Some(data) = defaults.font_data.get(name) {
            ctx.add_font(FontInsert::new(&format!("{}-{name}", weight.family()), (**data).clone(), into(FontPriority::Lowest)));
        }
    }
    ctx.data_mut(|d| d.insert_temp(id, true));
    None
}

/// The count of changes alone.
pub fn changes() -> u64 {
    ACTIVE.lock().unwrap().0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(version_of("release:04.9300:\nbuild:1"), Some("4.93".into()));
        assert_eq!(version_of("release:02.8000:"), Some("2.80".into()));
        assert_eq!(version_of("nothing"), None);
    }

    /// The user's own firmware, where this machine keeps it: `NAGARE_FIRMWARE`, if set.
    #[test]
    #[ignore]
    fn reads_the_months() {
        let path = std::env::var("NAGARE_FIRMWARE").expect("NAGARE_FIRMWARE");
        let fw = open(Path::new(&path)).unwrap();
        let m = &fw.assets.months;
        assert_eq!(m.day.len(), 12);
        assert!(m.day.iter().chain(&m.night).all(|m| m.len() == MONTH_W * MONTH_H * 4));
        // Nagare's palette rebuilds the texture to within 19 levels, rms, the right way up.
        let fit = crate::particles::iridescent_texels(&crate::settings::IRIDESCENT_PALETTE);
        let sq: f64 = fw.assets.iridescent.iter().zip(&fit).enumerate().filter(|(i, _)| i % 4 != 3).map(|(_, (a, b))| (*a as f64 - *b as f64).powi(2)).sum();
        let rms = (sq / (128.0 * 128.0 * 3.0)).sqrt();
        assert!(rms < 25.0, "iridescent rms {rms}");
        // The interface's sounds.
        for (label, s) in &fw.assets.sounds {
            let frames = s.stereo.len() / 2;
            let peak = s.stereo.iter().fold(0f32, |m, v| m.max(v.abs()));
            let rms = (s.stereo.iter().map(|v| v * v).sum::<f32>() / s.stereo.len().max(1) as f32).sqrt();
            eprintln!("{label}: {} Hz, {:.3} s, peak {peak:.3}, rms {rms:.3}", s.rate, frames as f64 / s.rate as f64);
        }
        assert!(fw.assets.sound("snd_cursor").is_some());
        let icon = fw.assets.play_icon.as_ref().expect("the play symbol");
        assert_eq!((icon.width, icon.height), (70, 70));
        // Light, its triangle in the alpha: opaque in the middle, clear in the corner.
        let mid = &icon.rgba[(35 * 70 + 30) * 4..][..4];
        assert!(mid[3] == 255 && mid[0] > 150, "{mid:?}");
        assert_eq!(icon.rgba[3], 0);
        eprintln!("{} {:?}", fw.dev_flash.display(), fw.version);
    }
}

