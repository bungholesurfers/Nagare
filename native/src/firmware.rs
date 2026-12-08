//! The user's own firmware, as the app finds and keeps it. Nagare reads it from a copy of its own - only the files it
//! uses (the scene's `firmware::USED`), in the firmware's own layout, `dev_flash\...`, under `store()`: the local app
//! data, which stays on this machine - so that the RPCS3 it came from can move or go. A start reads the copy and writes
//! nothing; the copy is made the first time a firmware is found (looked for where RPCS3 usually is) or chosen, and made
//! again, file by file where a file differs, at Look again and Choose. Forget deletes it.
//!
//! It can also come straight from Sony's update file, `PS3UPDAT.PUP`, through `nagare-pup`: one the user has (Update
//! File), or the current one, downloaded from Sony's update server at Download from Sony - the only time Nagare asks
//! Sony's servers for anything, and only on that click. The download is held in memory, checked against the releases
//! Nagare knows, and only the files of `USED` are taken out of it and written; the update itself never touches the disk.
//!
//! The config keeps where it came from (`firmware`: `{ "from": PATH }` - a folder, an update file, or the update's
//! address), or false after Forget. Under `--test` only
//! `--firmware PATH` is read, straight from where it lies, and nothing is written, so that a test's frames depend on
//! nothing but what it names.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use nagare_scene::firmware::{self as fw, Active};
use serde_json::{json, Value};

pub enum Status {
    /// Forgotten, or a test's.
    Off,
    Working,
    /// Looked for and not found.
    Missing,
    /// Read: from the copy, and where the copy came from - a folder, an update file, or the address of Sony's.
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
    picking: Option<Receiver<Option<Job>>>,
    /// What a read under way is doing, for the panel: empty for a read with nothing to tell.
    progress: Arc<Mutex<String>>,
    /// The version Sony's update list last named, once asked.
    latest: Arc<Mutex<Option<String>>>,
}

/// What a read is asked to do.
enum Job {
    /// The copy, or, without one, a copy made from `from` or from what `find` finds.
    Start(Option<PathBuf>),
    /// A copy made from this, which the user chose.
    Import(PathBuf),
    /// A copy made from what `find` finds.
    Find,
    /// A copy made from this update file, which the user chose.
    Update(PathBuf),
    /// A copy made from the update Sony's update server offers now, unless the copy is that version already; the copy's
    /// source, kept if so.
    Download(Option<PathBuf>),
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
        let mut f = Firmware { from, off, status: Status::Off, test, loading: None, picking: None, progress: Arc::default(), latest: Arc::default() };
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
        self.progress.lock().unwrap().clear();
        let (progress, latest) = (self.progress.clone(), self.latest.clone());
        let work = move || {
            let _ = tx.send(work(job, &progress, &latest));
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

    /// Downloads Sony's current update and takes what Nagare uses out of it: the panel's Download from Sony.
    pub fn download(&mut self) {
        if !self.test && !self.working() {
            self.run(Job::Download(self.from.clone()));
        }
    }

    /// The version Sony offers, once Download from Sony has asked.
    pub fn latest(&self) -> Option<String> {
        self.latest.lock().unwrap().clone()
    }

    /// Opens the folder picker, on a thread of its own; what it returns is copied and read as `poll` finds it.
    pub fn pick(&mut self) {
        self.open_picker(|| pick_folder().map(Job::Import));
    }

    /// Opens the file picker for an update file, as `pick` opens the folder picker.
    pub fn pick_update(&mut self) {
        self.open_picker(|| pick_update_file().map(Job::Update));
    }

    fn open_picker(&mut self, pick: fn() -> Option<Job>) {
        if self.picking.is_some() || self.test {
            return;
        }
        let (tx, rx) = channel();
        self.picking = Some(rx);
        let _ = std::thread::Builder::new().name("firmware picker".into()).spawn(move || {
            let _ = tx.send(pick());
        });
    }

    /// What a read under way is doing, if it says.
    pub fn progress(&self) -> Option<String> {
        let p = self.progress.lock().unwrap();
        (self.working() && !p.is_empty()).then(|| p.clone())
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
                    if let Some(job) = picked {
                        self.run(job);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.picking = None,
                Err(_) => {}
            }
        }
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(status) => {
                    if let Status::Found(_, Some(from)) = &status {
                        self.from = Some(from.clone());
                    }
                    self.status = status;
                    self.loading = None;
                }
                // The read ended without a word: it failed partway, and crash.log beside the config says where.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let at = self.from.clone().or_else(store).unwrap_or_default();
                    self.status = Status::Broken(at, "the read stopped partway (crash.log beside the config says where)".into());
                    self.loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// What the renderers draw from it, by the settings' switches, if it is read.
    /// The firmware's assets for the interface - its sounds and the play symbol - while one is read, and whether its
    /// sounds stay silent: under `--test` they do.
    pub fn interface(&self) -> (Option<std::sync::Arc<fw::Assets>>, bool) {
        match &self.status {
            Status::Found(f, _) => (Some(f.assets.clone()), self.test),
            _ => (None, self.test),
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

    pub fn active(&self, months: bool, iridescent: bool, fonts: bool, boot_logo: bool) -> Option<Active> {
        match &self.status {
            Status::Found(f, _) if months || iridescent || fonts || boot_logo => Some(Active { assets: f.assets.clone(), months, iridescent, fonts, boot_logo }),
            _ => None,
        }
    }
}

fn work(job: Job, progress: &Mutex<String>, latest: &Mutex<Option<String>>) -> Status {
    let Some(store) = store() else { return Status::Broken(PathBuf::new(), "no local app data folder to keep it in".into()) };
    let source = match job {
        Job::Update(p) => {
            *progress.lock().unwrap() = "Reading the update file...".into();
            return match read_update(&p) {
                Ok(data) => from_update(&data, &store, p, progress),
                Err(e) => Status::Broken(p, e),
            };
        }
        Job::Download(from) => {
            // The copy's version, if it is whole: what Sony offers is downloaded only if it differs.
            let have = fw::open(&store).ok().filter(|_| fw::complete(&store)).and_then(|f| f.version);
            return match download(progress, latest, have.as_deref()) {
                Ok(Some((data, url))) => from_update(&data, &store, PathBuf::from(url), progress),
                Ok(None) => match fw::open(&store) {
                    Ok(f) => Status::Found(f, from),
                    Err(e) => Status::Broken(store, e),
                },
                Err(e) => {
                    eprintln!("firmware: {e}");
                    Status::Broken(PathBuf::from(nagare_pup::list::URL), e)
                }
            };
        }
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
            // Taken from an update file that is still there: taken from it again.
            if let Some(p) = from.clone().filter(|p| is_update_file(p) && p.is_file()) {
                return match read_update(&p) {
                    Ok(data) => from_update(&data, &store, p, progress),
                    Err(e) => Status::Broken(p, e),
                };
            }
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

/// The files of `USED` out of an update file's `data`, written into the copy at `store`, which is then read.
fn from_update(data: &[u8], store: &Path, from: PathBuf, progress: &Mutex<String>) -> Status {
    *progress.lock().unwrap() = "Checking it and taking out what Nagare uses...".into();
    let read = nagare_pup::unpack(data, &|rel| fw::USED.contains(&rel))
        .and_then(|u| fw::import_files(&u.files, store).map(|_| u))
        .and_then(|u| fw::open(store).map(|f| (f, u)));
    match read {
        Ok((f, u)) => {
            let known = u.known.map_or("a release Nagare does not know", |_| "as Sony published it");
            eprintln!("firmware: {} ({known}) taken from {}", u.version, from.display());
            Status::Found(f, Some(from))
        }
        Err(e) => {
            eprintln!("firmware: {}: {e}", from.display());
            Status::Broken(from, e)
        }
    }
}

/// An update file the user has, read whole into memory - unless it is larger than any update, which is refused unread.
fn read_update(p: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    if len > MAX_UPDATE {
        return Err(format!("{} MB, more than an update", len / 1_000_000));
    }
    let mut data = Vec::with_capacity(len as usize);
    file.take(MAX_UPDATE).read_to_end(&mut data).map_err(|e| e.to_string())?;
    Ok(data)
}

/// Whether `from` names an update file rather than a folder.
pub fn is_update_file(from: &Path) -> bool {
    from.extension().is_some_and(|e| e.eq_ignore_ascii_case("pup"))
}

/// Whether `from` is the address of Sony's update.
pub fn is_download(from: &Path) -> bool {
    from.to_str().is_some_and(|s| s.starts_with("http://") || s.starts_with("https://"))
}

/// The largest update file Nagare takes: Sony's are about 200 MB.
const MAX_UPDATE: u64 = 400 << 20;

/// Whether `url` is on Sony's update hosts, *.ps3.update.playstation.net, and nothing else: `http://HOST/PATH` in plain
/// characters alone, so that no user, port, query, fragment, escape or backslash can lead the request anywhere but the
/// host it seems to name.
#[cfg(windows)]
fn sony(url: &str) -> Result<(), String> {
    let host = url
        .strip_prefix("http://")
        .filter(|rest| rest.bytes().all(|b| b.is_ascii_alphanumeric() || b"./-_".contains(&b)))
        .and_then(|rest| rest.split_once('/'))
        .map_or("", |(host, _)| host);
    if host.ends_with(".ps3.update.playstation.net") {
        Ok(())
    } else {
        Err(format!("Sony's update list points somewhere else: {url}"))
    }
}

/// Whether the release `offered` is older than `have`: "4.92" than "4.93".
#[cfg(windows)]
fn older(offered: &str, have: &str) -> bool {
    let order = |v: &str| -> Option<(u32, u32)> {
        let (major, minor) = v.trim().split_once('.')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    };
    matches!((order(offered), order(have)), (Some(o), Some(h)) if o < h)
}

/// Sony's current update, downloaded into memory: the list a PS3 reads, then the update it names, from Sony's update
/// hosts alone, over plain HTTP as Sony serves it - unless it is `have`, the copy's version, which leaves None. Only a
/// version Nagare knows, and none older than the copy's, is downloaded, and it has to be the very file Sony published.
#[cfg(windows)]
fn download(progress: &Mutex<String>, latest: &Mutex<Option<String>>, have: Option<&str>) -> Result<Option<(Vec<u8>, String)>, String> {
    use nagare_pup::{known, list};
    use std::io::Read;
    use std::time::Duration;
    // Through the proxy, if the Network settings set one for the firmware; never one from the environment.
    let proxy = crate::net::proxy_for(crate::net::Use::Firmware)?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(proxy)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .user_agent(format!("Nagare/{} (firmware)", crate::version::CURRENT))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(1800)))
        .build()
        .into();
    let get = |url: &str| -> Result<ureq::http::Response<ureq::Body>, String> {
        sony(url)?;
        let response = agent.get(url).call().map_err(|e| crate::net::explained(crate::net::Use::Firmware, format!("Sony's update server: {e}")))?;
        match response.status().as_u16() {
            200 => Ok(response),
            status => Err(format!("Sony's update server answered {status}")),
        }
    };
    *progress.lock().unwrap() = "Asking Sony for the current update...".into();
    let text = get(list::URL)?.into_body().into_with_config().limit(64 << 10).read_to_string().map_err(|e| e.to_string())?;
    let update = list::parse(&text).ok_or("Sony's update list names no update")?;
    let version = update.short_version();
    *latest.lock().unwrap() = Some(version.clone());
    if have == Some(version.as_str()) {
        return Ok(None);
    }
    // Never back to a release older than the copy's: the list comes over plain HTTP, so anyone on the way could name one.
    if let Some(have) = have.filter(|have| older(&version, have)) {
        return Err(format!("Sony's update list offers {version}, older than the {have} you have, which Nagare keeps"));
    }
    let expected = offered(&version)?;
    let response = get(&update.url)?;
    let total = response.headers().get("content-length").and_then(|l| l.to_str().ok()).and_then(|l| l.parse::<u64>().ok());
    if let Some(t) = total.filter(|&t| t != expected.size) {
        return Err(format!("Sony's server offers {t} bytes, where {version} is {}", expected.size));
    }
    if total.is_some_and(|t| t > MAX_UPDATE) {
        return Err("Sony's server offers more than an update".into());
    }
    let mut reader = response.into_body().into_with_config().limit(MAX_UPDATE + 1).reader();
    let mut data = Vec::with_capacity(total.unwrap_or(0) as usize);
    let mut chunk = vec![0u8; 1 << 20];
    let mb = |n: u64| (n + 500_000) / 1_000_000;
    loop {
        let n = reader.read(&mut chunk).map_err(|e| crate::net::explained(crate::net::Use::Firmware, format!("the download broke off: {e}")))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        *progress.lock().unwrap() = match total {
            Some(t) => format!("Downloading system software {version}: {} of {} MB", mb(data.len() as u64), mb(t)),
            None => format!("Downloading system software {version}: {} MB", mb(data.len() as u64)),
        };
    }
    *progress.lock().unwrap() = format!("Checking it is the {version} Sony published...");
    if known::identify(&data).is_none_or(|k| k.version != expected.version) {
        return Err(format!("the download is not the {version} Sony published"));
    }
    Ok(Some((data, update.url)))
}

/// The release Sony's list names, if Nagare knows it - checked before a byte of it is downloaded. The list and the
/// update both come over plain HTTP, so anyone on the way could name a version Nagare cannot check and hand over a
/// file of their own, whose HMAC proves nothing (its key is public). A version Sony releases later waits for a Nagare
/// that knows it, or for the user to choose its file themselves (Update File).
#[cfg(windows)]
fn offered(version: &str) -> Result<&'static nagare_pup::known::Release, String> {
    nagare_pup::known::RELEASES.iter().find(|r| r.version == version).ok_or_else(|| {
        format!(
            "Sony offers {version}, which this Nagare does not know yet, so it cannot check the download is Sony's. A              Nagare update will know it; or choose an update file yourself under Other Sources"
        )
    })
}

#[cfg(not(windows))]
fn download(_: &Mutex<String>, _: &Mutex<Option<String>>, _: Option<&str>) -> Result<Option<(Vec<u8>, String)>, String> {
    Err("downloading the update is for Windows for now; choose an update file instead".into())
}

/// A path as the panel shows it: the home folder as ~.
pub fn show(path: &Path) -> String {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    match home.and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
    }
}

/// Windows' own file picker, for an update file; None if it was cancelled.
#[cfg(windows)]
fn pick_update_file() -> Option<PathBuf> {
    use windows::core::w;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let options = dialog.GetOptions().ok()?;
        dialog.SetOptions(options | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM).ok()?;
        let filters = [COMDLG_FILTERSPEC { pszName: w!("PS3 system software update"), pszSpec: w!("*.PUP") }];
        dialog.SetFileTypes(&filters).ok()?;
        dialog.SetTitle(w!("Choose a PS3 system software update")).ok()?;
        dialog.SetOkButtonLabel(w!("Use This Update")).ok()?;
        dialog.Show(None).ok()?;
        let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path.map(PathBuf::from)
    }
}

#[cfg(not(windows))]
fn pick_update_file() -> Option<PathBuf> {
    None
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

#[cfg(all(test, windows))]
mod tests {
    /// Download from Sony takes only a release it can check: one Nagare knows by its size and SHA-1.
    #[test]
    fn only_known_releases_download() {
        assert_eq!(super::offered("4.93").map(|r| r.version), Ok("4.93"));
        let refused = super::offered("4.94").err().unwrap_or_default();
        assert!(refused.contains("4.94") && refused.contains("does not know"), "{refused}");
        // Never back: an older release than the copy's is refused, a newer one taken.
        assert!(super::older("4.92", "4.93") && super::older("3.55", "4.88"));
        assert!(!super::older("4.93", "4.92") && !super::older("4.93", "4.93") && !super::older("4.93", "unknown"));
    }

    /// Requests go to Sony's update hosts alone: no user, port, query, fragment or backslash leads one elsewhere.
    #[test]
    fn only_sony_hosts() {
        assert!(super::sony(nagare_pup::list::URL).is_ok());
        assert!(super::sony("http://dus01.ps3.update.playstation.net/update/ps3/image/us/2026_0318_a2b60b6ac1d2e49e230144345616927c/PS3UPDAT.PUP").is_ok());
        for refused in [
            "http://192.168.1.1:8080?.ps3.update.playstation.net/PS3UPDAT.PUP",
            "http://evil.example#.ps3.update.playstation.net/PS3UPDAT.PUP",
            "http://evil.example\\.ps3.update.playstation.net/PS3UPDAT.PUP",
            "http://user@dus01.ps3.update.playstation.net/PS3UPDAT.PUP",
            "http://dus01.ps3.update.playstation.net:8080/PS3UPDAT.PUP",
            "http://dus01.ps3.update.playstation.net.evil.example/PS3UPDAT.PUP",
            "https://dus01.ps3.update.playstation.net/PS3UPDAT.PUP",
            "http://dus01.ps3.update.playstation.net",
        ] {
            assert!(super::sony(refused).is_err(), "{refused}");
        }
    }

    /// The whole path a click on Download from Sony takes, into a folder of the test's own (`NAGARE_STORE`): Sony's
    /// list, the update, its check against the release, and the files taken out and read. Ignored: it downloads
    /// about 206 MB.
    #[test]
    #[ignore]
    fn downloads_from_sony() {
        let Some(store) = std::env::var_os("NAGARE_STORE") else { return };
        let (progress, latest) = (std::sync::Mutex::new(String::new()), std::sync::Mutex::new(None));
        let t = std::time::Instant::now();
        let (data, url) = super::download(&progress, &latest, None).unwrap().unwrap();
        // Asked again with that version in hand, it downloads nothing.
        assert!(super::download(&progress, &latest, latest.lock().unwrap().clone().as_deref()).unwrap().is_none());
        println!("{url}: {} bytes in {:?}; last said {:?}", data.len(), t.elapsed(), progress.lock().unwrap());
        match super::from_update(&data, std::path::Path::new(&store), url.into(), &progress) {
            super::Status::Found(f, _) => println!("read {:?}", f.version),
            _ => panic!("not read"),
        }
    }

    /// Sony's list through the SOCKS5 proxy `NAGARE_TEST_PROXY` names (host:port): socks5h with a login of its own,
    /// then socks5; then a proxy nothing listens at (`NAGARE_TEST_DEAD`), which fails rather than go without it.
    /// Ignored: it needs a proxy running.
    #[test]
    #[ignore]
    fn through_a_proxy() {
        let Some(proxy) = std::env::var("NAGARE_TEST_PROXY").ok() else { return };
        let (progress, latest) = (std::sync::Mutex::new(String::new()), std::sync::Mutex::new(None));
        for (scheme, isolate) in [("socks5h", true), ("socks5", false)] {
            crate::net::follow(&crate::net::Network { proxy: format!("{scheme}://{proxy}"), isolate, ..Default::default() });
            let got = super::download(&progress, &latest, Some("4.93")).unwrap();
            assert!(got.is_none());
            println!("{scheme}: Sony offers {:?}", latest.lock().unwrap());
        }
        let dead = std::env::var("NAGARE_TEST_DEAD").unwrap_or_else(|_| "127.0.0.1:9".into());
        crate::net::follow(&crate::net::Network { proxy: format!("socks5h://{dead}"), ..Default::default() });
        let e = super::download(&progress, &latest, Some("4.93")).unwrap_err();
        println!("dead proxy: {e}");
        assert!(e.contains("through the proxy"), "{e}");
        // Set for the updates only, the firmware goes directly.
        crate::net::follow(&crate::net::Network { proxy: format!("socks5h://{dead}"), firmware: false, ..Default::default() });
        assert!(super::download(&progress, &latest, Some("4.93")).unwrap().is_none());
        crate::net::follow(&crate::net::Network::default());
    }

    /// With the version Sony offers in hand (4.93 when this was written), the list alone is read: no download.
    #[test]
    #[ignore]
    fn up_to_date_downloads_nothing() {
        let (progress, latest) = (std::sync::Mutex::new(String::new()), std::sync::Mutex::new(None));
        let got = super::download(&progress, &latest, Some("4.93")).unwrap();
        let offered = latest.lock().unwrap().clone();
        assert_eq!(got.is_none(), offered.as_deref() == Some("4.93"), "{offered:?}");
        println!("Sony offers {offered:?}");
    }
}
