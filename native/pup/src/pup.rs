//! The update file, `PS3UPDAT.PUP`: big-endian, a header ("SCEUF"), a table of its files - each an id, an offset and
//! a size - a table of their HMAC-SHA1s and the header's own. The files are plain: `version.txt` (0x100), the
//! license, the updater, and `update_files.tar` (0x300), whose packages hold the system's files.

pub const VERSION_TXT: u64 = 0x100;
pub const UPDATE_FILES: u64 = 0x300;

pub struct Pup<'a> {
    pub image_version: u64,
    pub files: Vec<File<'a>>,
    /// The header up to its hash, and the hash: for `verify`.
    header: &'a [u8],
    header_hash: [u8; 20],
    hashes: Vec<(u64, [u8; 20])>,
}

pub struct File<'a> {
    pub id: u64,
    pub data: &'a [u8],
}

fn be64(b: &[u8], at: usize) -> Result<u64, String> {
    b.get(at..at + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap())).ok_or_else(|| format!("short at {at:#x}"))
}

impl<'a> Pup<'a> {
    pub fn read(b: &'a [u8]) -> Result<Pup<'a>, String> {
        if b.get(..5) != Some(b"SCEUF") {
            return Err("not a PS3 update file".into());
        }
        let image_version = be64(b, 0x10)?;
        let count = be64(b, 0x18)? as usize;
        let header_len = be64(b, 0x20)? as usize;
        let data_len = be64(b, 0x28)?;
        if count == 0 || count > 256 || header_len > b.len() || header_len < 0x30 + count * 64 + 20 {
            return Err(format!("a header of {count} files in {header_len} bytes"));
        }
        if (header_len as u64).checked_add(data_len).is_none_or(|end| end > b.len() as u64) {
            return Err(format!("{} bytes, where the header says {}: cut short", b.len(), header_len as u64 + data_len));
        }
        let mut files = Vec::with_capacity(count);
        let mut hashes = Vec::with_capacity(count);
        for i in 0..count {
            let e = 0x30 + i * 0x20;
            let (id, offset, size) = (be64(b, e)?, be64(b, e + 8)? as usize, be64(b, e + 16)? as usize);
            let data = offset.checked_add(size).and_then(|end| b.get(offset..end)).ok_or_else(|| format!("file {id:#x} runs past the end"))?;
            files.push(File { id, data });
            let h = 0x30 + count * 0x20 + i * 0x20;
            hashes.push((be64(b, h)?, b[h + 8..h + 28].try_into().unwrap()));
        }
        let at = 0x30 + count * 0x40;
        Ok(Pup { image_version, files, header: &b[..at], header_hash: b[at..at + 20].try_into().unwrap(), hashes })
    }

    pub fn file(&self, id: u64) -> Option<&'a [u8]> {
        self.files.iter().find(|f| f.id == id).map(|f| f.data)
    }

    /// Each file's HMAC-SHA1 and the header's, under `key`: Sony's own check that the file is whole and theirs.
    pub fn verify(&self, key: &[u8]) -> Result<(), String> {
        use hmac::{Hmac, KeyInit, Mac};
        let mac = |data: &[u8]| {
            let mut m = Hmac::<sha1::Sha1>::new_from_slice(key).expect("any key length");
            m.update(data);
            m.finalize().into_bytes()
        };
        for (index, hash) in &self.hashes {
            let f = self.files.get(*index as usize).ok_or("a hash of no file")?;
            if mac(f.data)[..] != hash[..] {
                return Err(format!("file {:#x} is not what Sony signed", f.id));
            }
        }
        if mac(self.header)[..] != self.header_hash[..] {
            return Err("the header is not what Sony signed".into());
        }
        Ok(())
    }
}
