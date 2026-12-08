//! Sony's retail update files that Nagare knows, by their size and SHA-1, as psdevwiki's pages for each version
//! give them. Sony serves the update over plain HTTP, so a downloaded file is taken as Sony's only when it is one of
//! these; a file of a version not listed here is read, but said to be unknown.

pub struct Release {
    pub version: &'static str,
    pub size: u64,
    pub sha1: &'static str,
}

pub const RELEASES: &[Release] = &[
    Release { version: "4.93", size: 206_197_916, sha1: "ae2a4f49ec6c09d124fed20f84231ce27d10c7b7" },
    Release { version: "4.92", size: 206_177_436, sha1: "f998395780765addd5ea13975f6af2484c3eb84b" },
    Release { version: "4.91", size: 206_187_676, sha1: "6c5e520b64cd39d28edc19e0f1a5c3e04d0c3d8a" },
    Release { version: "4.90", size: 206_126_236, sha1: "093f8698b54b78dcb701de2043f82639de51d63b" },
    Release { version: "4.89", size: 206_197_040, sha1: "ad956c95e54ec5dbf9c31049760c867be5b6fc82" },
    Release { version: "4.88", size: 206_146_716, sha1: "193d5a4599a2d5c526f85e6b6e91dcd877a68e4e" },
    Release { version: "3.55", size: 178_890_320, sha1: "a3a0d1c61e17c6a58a5fa247a3dbb51524329e0a" },
    Release { version: "3.15", size: 171_809_237, sha1: "fc4e891e84333f9b37ff7f253eca165aa416c6ad" },
    Release { version: "2.70", size: 149_369_197, sha1: "75049536382808b734d6c9c2cd838358df0aab0f" },
    Release { version: "2.60", size: 145_394_063, sha1: "0753ae458e0c94ea0f16e20324ac6b397a45b33a" },
    Release { version: "2.53", size: 144_179_982, sha1: "30050179863704e2d3c4e8032fa00bfa4df4ab51" },
];

/// The release `data` is, if Nagare knows it.
pub fn identify(data: &[u8]) -> Option<&'static Release> {
    use sha1::Digest;
    let size = data.len() as u64;
    let candidates: Vec<_> = RELEASES.iter().filter(|r| r.size == size).collect();
    if candidates.is_empty() {
        return None;
    }
    let digest = sha1::Sha1::digest(data);
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    candidates.into_iter().find(|r| r.sha1 == hex)
}
