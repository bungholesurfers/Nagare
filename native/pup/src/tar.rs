//! The tar archives the update file nests: `update_files.tar` in the PUP, and inside each of its packages, once
//! decrypted, the files of dev_flash. POSIX ustar: 512-byte headers, the name (with ustar's prefix), the size in
//! octal, the type; each file's data padded to 512. Only the entries are read, nothing is written.

/// An entry: its path as the archive has it and its data.
pub struct Entry<'a> {
    pub name: String,
    pub data: &'a [u8],
    /// A regular file (type '0' or NUL); directories and links are passed over by the callers.
    pub file: bool,
}

/// The entries of `tar`, in order; an error at the first header that does not read.
pub fn entries(tar: &[u8]) -> Result<Vec<Entry<'_>>, String> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 512 <= tar.len() {
        let h = &tar[at..at + 512];
        if h.iter().all(|&b| b == 0) {
            break;
        }
        let field = |from: usize, len: usize| {
            let f = &h[from..from + len];
            String::from_utf8_lossy(&f[..f.iter().position(|&b| b == 0).unwrap_or(len)]).into_owned()
        };
        let size_text = field(124, 12);
        let size = u64::from_str_radix(size_text.trim_matches(|c: char| c == ' ' || c == '\0'), 8)
            .map_err(|_| format!("a tar header at {at:#x} with size {size_text:?}"))? as usize;
        let mut name = field(0, 100);
        if &h[257..262] == b"ustar" {
            let prefix = field(345, 155);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let kind = h[156];
        let start = at + 512;
        let data = tar.get(start..start + size).ok_or_else(|| format!("{name}: runs past the archive"))?;
        out.push(Entry { name, data, file: kind == b'0' || kind == 0 });
        at = start + size.div_ceil(512) * 512;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, size: usize) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let s = format!("{size:011o}\0");
        h[124..136].copy_from_slice(s.as_bytes());
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h
    }

    #[test]
    fn reads_entries() {
        let mut tar = Vec::new();
        tar.extend_from_slice(&header("dev_flash/a.txt", 3));
        tar.extend_from_slice(b"abc");
        tar.resize(1024, 0);
        tar.extend_from_slice(&header("b", 0));
        tar.resize(tar.len() + 1024, 0);
        let e = entries(&tar).unwrap();
        assert_eq!(e.len(), 2);
        assert_eq!((e[0].name.as_str(), e[0].data, e[0].file), ("dev_flash/a.txt", &b"abc"[..], true));
        assert_eq!(e[1].data.len(), 0);
    }
}
