//! `ps3-updatelist.txt`, the list a PS3 reads to find its update: one record a line, `;`-terminated `Key=Value`
//! pairs, a `# US` comment above them. The record whose CDN ends in `PS3UPDAT.PUP` is the whole update; the one with
//! an `IncrementalUpdateVersion` is a patch, for consoles already on the previous version.

/// Where the US list is. The update file is the same for every region.
pub const URL: &str = "http://fus01.ps3.update.playstation.net/update/ps3/list/us/ps3-updatelist.txt";

#[derive(Debug, PartialEq)]
pub struct Update {
    /// As the list writes it: "4.9300".
    pub version: String,
    pub url: String,
}

impl Update {
    /// "4.93". The list comes over plain HTTP, so a version that is not plain digits comes back whole, to match no
    /// release Nagare knows.
    pub fn short_version(&self) -> String {
        let v = self.version.trim();
        match v.split_once('.') {
            Some((major, minor)) => format!("{major}.{}", minor.get(..2).unwrap_or(minor)),
            None => v.to_string(),
        }
    }
}

pub fn parse(text: &str) -> Option<Update> {
    text.lines().filter(|l| !l.trim_start().starts_with('#')).find_map(|line| {
        let field = |key: &str| {
            line.split(';').find_map(|kv| kv.trim().strip_prefix(key)?.strip_prefix('=').map(str::to_string))
        };
        let url = field("CDN")?;
        let whole = url.ends_with("/PS3UPDAT.PUP") && field("IncrementalUpdateVersion").is_none();
        // Plain HTTP only: Sony's update hosts do not serve their own name over HTTPS.
        (whole && url.starts_with("http://")).then(|| Update { version: field("SystemSoftwareVersion").unwrap_or_default(), url })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_list() {
        let text = "# US\r\nDest=84;CompatibleSystemSoftwareVersion=4.9300-;\r\n\
            Dest=84;IncrementalUpdateVersion=00010b72-00010b72;ImageVersion=00010b94;SystemSoftwareVersion=4.9300;CDN=http://dus01.ps3.update.playstation.net/update/ps3/image/us/2026_0318_a2b60b6ac1d2e49e230144345616927c/PS3PATCH.PUP;CDN_Timeout=30;\r\n\
            Dest=84;ImageVersion=00010b94;SystemSoftwareVersion=4.9300;CDN=http://dus01.ps3.update.playstation.net/update/ps3/image/us/2026_0318_a2b60b6ac1d2e49e230144345616927c/PS3UPDAT.PUP;CDN_Timeout=30;\r\n";
        let u = parse(text).unwrap();
        assert_eq!(u.version, "4.9300");
        assert_eq!(u.short_version(), "4.93");
        assert!(u.url.ends_with("2026_0318_a2b60b6ac1d2e49e230144345616927c/PS3UPDAT.PUP"));
        // A version cut inside a character is not cut.
        assert_eq!(Update { version: "4.9é00".into(), url: String::new() }.short_version(), "4.9é00");
    }
}
