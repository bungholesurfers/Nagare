//! The user's own firmware, as the app finds and keeps it. Nagare reads it from a copy of its own - only the files it
//! uses (the scene's `firmware::USED`), in the firmware's own layout, `dev_flash\...`, under `store()`: the local app
//! data, which stays on this machine - so that the RPCS3 it came from can move or go. A start reads the copy and writes
//! nothing; the copy is made the first time a firmware is found (looked for where RPCS3 usually is) or chosen, and made
//! again, file by file where a file differs, at Look again and Choose. Forget deletes it.
//!
//! The config keeps where it came from (`firmware`: `{ "from": PATH }`), or false after Forget. Under `--test` only
//! `--firmware PATH` is read, straight from where it lies, and nothing is written, so that a test's frames depend on
//! nothing but what it names.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

use nagare_scene::firmware::{self as fw, Active};
use serde_json::{json, Value};

pub enum Status {
    /// Forgotten, or a test's.
    Off,
    Working,
    /// Looked for and not found.
    Missing,
    /// Read: from the copy, and where the copy came from.
    Found(fw::Firmware, Option<PathBuf>),
    /// Found or chosen there, and not read.
    Broken(PathBuf, String),
}

pub struct Firmware {
    /// Where the copy came from, as the config keeps it.
    pub from: Option<PathBuf>,
    pub off: bool,
    pub status: Status,
    test: bool,
    loading: Option<Receiver<Status>>,
    picking: Option<Receiver<Option<PathBuf>>>,
}

/// What a read is asked to do.
enum Job {
    /// The copy, or, without one, a copy made from `from` or from what `find` finds.
    Start(Option<PathBuf>),
    /// A copy made from this, which the user chose.
    Import(PathBuf),
    /// A copy made from what `find` finds.
    Find,
    /// A test's: read in place.
    InPlace(PathBuf),
}

/// The app's folder for the copy: the local app data, not the roaming, nor the config's folder.
pub fn store() -> Option<PathBuf> {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        return env("LOCALAPPDATA").map(|p| p.join("Nagare").join("firmware"));
    }
    let home = env("HOME")?;
    if cfg!(target_os = "macos") {
        return Some(home.join("Library/Application Support/Nagare/firmware"));
    }
    Some(env("XDG_DATA_HOME").filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local/share")).join("nagare/firmware"))
}

impl Firmware {
    /// From the config's `firmware`, and reading it now.
    pub fn new(saved: Option<&Value>, test: bool, given: Option<PathBuf>) -> Self {
        let from = saved.and_then(|v| v["from"].as_str()).filter(|s| !s.is_empty()).map(PathBuf::from);
        let off = matches!(saved, Some(Value::Bool(false)));
        let mut f = Firmware { from, off, status: Status::Off, test, loading: None, picking: None };
        match (given, test, off) {
            (Some(p), _, _) => f.run(Job::InPlace(p)),
            (None, false, false) => f.run(Job::Start(f.from.clone())),
            _ => {}
        }
        f
    }

    /// What the config keeps.
    pub fn to_json(&self) -> Value {
        match (&self.from, self.off) {
            (_, true) => false.into(),
            (Some(p), _) => json!({ "from": p.display().to_string() }),
            (None, _) => Value::Null,
        }
    }

    fn run(&mut self, job: Job) {
        self.off = false;
        self.status = Status::Working;
        let (tx, rx) = channel();
        self.loading = Some(rx);
        let work = move || {
            let _ = tx.send(work(job));
        };
        if std::thread::Builder::new().name("firmware".into()).spawn(work).is_err() {
            self.status = Status::Missing;
            self.loading = None;
        }
    }

    /// Looks for it again and copies it afresh: the panel's Look again.
    pub fn find(&mut self) {
        if !self.test {
            self.run(Job::Find);
        }
    }

    /// Deletes the copy and reads none: the panel's Forget.
    pub fn forget(&mut self) {
        self.loading = None;
        self.status = Status::Off;
        self.off = true;
        self.from = None;
        if self.test {
            return;
        }
        if let Some(dir) = store() {
            if dir.is_dir() {
                if let Err(e) = std::fs::remove_dir_all(&dir) {
                    eprintln!("firmware: {}: {e}", dir.display());
                }
            }
        }
    }

    /// Opens the folder picker, on a thread of its own; what it returns is copied and read as `poll` finds it.
    pub fn pick(&mut self) {
        if self.picking.is_some() || self.test {
            return;
        }
        let (tx, rx) = channel();
        self.picking = Some(rx);
        let _ = std::thread::Builder::new().name("firmware picker".into()).spawn(move || {
            let _ = tx.send(pick_folder());
        });
    }

    pub fn picking(&self) -> bool {
        self.picking.is_some()
    }

    pub fn working(&self) -> bool {
        self.loading.is_some()
    }

    /// Takes in what the threads have finished.
    pub fn poll(&mut self) {
        if let Some(rx) = &self.picking {
            match rx.try_recv() {
                Ok(picked) => {
                    self.picking = None;
                    if let Some(p) = picked {
                        self.run(Job::Import(p));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.picking = None,
                Err(_) => {}
            }
        }
        if let Some(rx) = &self.loading {
            if let Ok(status) = rx.try_recv() {
                if let Status::Found(_, Some(from)) = &status {
                    self.from = Some(from.clone());
                }
                self.status = status;
                self.loading = None;
            }
        }
    }

    /// What the renderers draw from it, by the settings' switches, if it is read.
    /// The firmware's assets for the interface's sounds: none under `--test`, which stays silent.
    pub fn sounds(&self) -> Option<std::sync::Arc<fw::Assets>> {
        match &self.status {
            Status::Found(f, _) if !self.test => Some(f.assets.clone()),
            _ => None,
        }
    }

    /// What a notice of it sounds like as it changes: 1 a read under way, 2 a firmware read, 3 none found or a failure.
    pub fn notice(&self) -> u8 {
        match self.status {
            Status::Working => 1,
            Status::Found(..) => 2,
            Status::Missing | Status::Broken(..) => 3,
            Status::Off => 0,
        }
    }

    pub fn active(&self, months: bool, iridescent: bool, fonts: bool) -> Option<Active> {
        match &self.status {
            Status::Found(f, _) if months || iridescent || fonts => Some(Active { assets: f.assets.clone(), months, iridescent, fonts }),
            _ => None,
        }
    }
}

fn work(job: Job) -> Status {
    let Some(store) = store() else { return Status::Broken(PathBuf::new(), "no local app data folder to keep it in".into()) };
    let source = match job {
        Job::InPlace(p) => {
            return match fw::open(&p) {
                Ok(f) => Status::Found(f, Some(p)),
                Err(e) => Status::Broken(p, e),
            }
        }
        Job::Start(from) => {
            // The copy, as a start finds it - unless it lacks a file this Nagare uses and an older one did not, which
            // is taken from where the copy came from, or from what `find` finds.
            let copy = match fw::open(&store) {
                Ok(f) if fw::complete(&store) => return Status::Found(f, from),
                copy => copy,
            };
            match (from.clone().filter(|p| fw::resolve(p).is_some()).or_else(fw::find), copy) {
                (Some(p), _) => p,
                (None, Ok(f)) => return Status::Found(f, from),
                (None, Err(_)) => return Status::Missing,
            }
        }
        Job::Import(p) => p,
        Job::Find => match fw::find() {
            Some(p) => p,
            None => return Status::Missing,
        },
    };
    // Where it came from: the RPCS3 folder, when the dev_flash is RPCS3's own.
    let from = |dev_flash: &Path| match dev_flash.parent() {
        Some(p) if dev_flash.file_name().is_some_and(|n| n == "dev_flash") => p.to_path_buf(),
        _ => dev_flash.to_path_buf(),
    };
    match fw::import(&source, &store).and_then(|dev_flash| fw::open(&store).map(|f| (f, dev_flash))) {
        Ok((f, dev_flash)) => {
            eprintln!("firmware: {} copied from {}", f.version.as_deref().unwrap_or("of no stated version"), dev_flash.display());
            Status::Found(f, Some(from(&dev_flash)))
        }
        Err(e) => {
            eprintln!("firmware: {e}");
            Status::Broken(source, e)
        }
    }
}

/// A path as the panel shows it: the home folder as ~.
pub fn show(path: &Path) -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    match home.and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// Windows' own folder picker; None if it was cancelled.
#[cfg(windows)]
fn pick_folder() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.SetTitle(w!("Choose your RPCS3 folder")).ok()?;
        dialog.SetOkButtonLabel(w!("Use this folder")).ok()?;
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn pick_folder() -> Option<PathBuf> {
    None
}
