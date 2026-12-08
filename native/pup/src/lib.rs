//! Nagare's reader of the PS3's system software update file, `PS3UPDAT.PUP`, as Sony publishes it: it takes out the
//! files of dev_flash that Nagare uses, in memory, and nothing else. Written from the formats' public documentation
//! (psdevwiki's PUP, Certified File, SELF and Keys pages), not from any other tool's code.
//!
//! The layers, outermost first: the update file (`pup`), checked by its HMAC; `update_files.tar` inside it (`tar`);
//! its `dev_flash_NNN` packages, signed and encrypted (`sce`); and inside each package's content, a tar of the files
//! under `dev_flash/`.

pub mod keys;
pub mod known;
pub mod list;
pub mod pup;
pub mod sce;
pub mod tar;

/// Files by their path under dev_flash, with their contents.
pub type Files = Vec<(String, Vec<u8>)>;

/// What came out of an update file.
pub struct Unpacked {
    /// Its version, as its `version.txt` gives it: "4.93".
    pub version: String,
    /// The release Nagare knows it as, if it does.
    pub known: Option<&'static known::Release>,
    /// The files asked for, by their path under dev_flash ("vsh/resource/coldboot.raf"), with their contents.
    pub files: Files,
}

/// Takes the files `wanted` names (by their path under dev_flash) out of the update file `data`. The packages are
/// opened on as many threads as the machine has, at most four, so a whole update is read in a few seconds.
pub fn unpack(data: &[u8], wanted: &(dyn Fn(&str) -> bool + Sync)) -> Result<Unpacked, String> {
    let known = known::identify(data);
    let pup = pup::Pup::read(data)?;
    pup.verify(&keys::PUP_HMAC).map_err(|e| format!("{e}: the file is damaged"))?;
    let version = pup
        .file(pup::VERSION_TXT)
        .map(|v| String::from_utf8_lossy(v).trim().to_string())
        .ok_or("no version.txt in the update")?;
    let update = pup.file(pup::UPDATE_FILES).ok_or("no update_files.tar in the update")?;
    let entries = tar::entries(update)?;
    // dev_flash's packages; dev_flash3's are the Blu-ray player's revocation lists.
    let packages: Vec<_> = entries.iter().filter(|e| e.file && e.name.starts_with("dev_flash_")).collect();
    if packages.is_empty() {
        return Err("no dev_flash packages in the update".into());
    }

    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<Result<Files, String>> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut found = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(package) = packages.get(i) else { break };
                        let segments = sce::open(package.data, &keys::PKG_ERK, &keys::PKG_RIV)
                            .map_err(|e| format!("{}: {e}", package.name))?;
                        // info0, info1, then the content: a tar of dev_flash's files.
                        let (_, content) = segments.last().ok_or_else(|| format!("{}: empty", package.name))?;
                        for e in tar::entries(content).map_err(|e| format!("{}: {e}", package.name))? {
                            if let Some(rel) = e.name.strip_prefix("dev_flash/").filter(|r| e.file && wanted(r)) {
                                found.push((rel.to_string(), e.data.to_vec()));
                            }
                        }
                    }
                    Ok(found)
                })
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap_or_else(|_| Err("a reader failed".into()))).collect()
    });
    let mut files = Vec::new();
    for r in results {
        files.extend(r?);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Unpacked { version, known, files })
}

#[cfg(test)]
mod tests {
    /// A whole update file, where `NAGARE_PUP` points: it reads, it is the release its hash says, and the files come
    /// out. Ignored, as no update file is in the repository.
    #[test]
    #[ignore]
    fn unpacks_an_update() {
        let Some(path) = std::env::var_os("NAGARE_PUP") else { return };
        let data = std::fs::read(path).unwrap();
        let t = std::time::Instant::now();
        let all = super::unpack(&data, &|_| true).unwrap();
        println!("{} ({:?}): {} files in {:?}", all.version, all.known.map(|k| k.version), all.files.len(), t.elapsed());
        for want in ["vsh/etc/version.txt", "vsh/resource/qgl/lines.qrc", "vsh/resource/coldboot.raf", "data/font/SCE-PS3-RD-R-LATIN.TTF"] {
            let f = all.files.iter().find(|f| f.0 == want).unwrap_or_else(|| panic!("{want} is not in it"));
            println!("{want}: {} bytes", f.1.len());
        }
        if let Some(dir) = std::env::var_os("NAGARE_DEV_FLASH") {
            // The same files as a dev_flash RPCS3 installed from it.
            let dir = std::path::PathBuf::from(dir);
            for want in ["vsh/etc/version.txt", "vsh/resource/qgl/lines.qrc", "vsh/resource/coldboot.raf", "vsh/resource/system_plugin.rco"] {
                let ours = &all.files.iter().find(|f| f.0 == want).unwrap().1;
                assert!(*ours == std::fs::read(dir.join(want)).unwrap(), "{want} differs");
            }
        }
    }
}
