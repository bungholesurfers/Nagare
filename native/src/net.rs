//! The way out to the network: directly, or through a SOCKS5 proxy, for each of the two things Nagare asks of it -
//! Software Update (GitHub) and the firmware's download (Sony's update server). After PimpMyShell's:
//!
//! - `socks5h://` has the proxy look names up too, so nothing about where Nagare is going leaves the PC but through
//!   it; `socks5://` looks them up here. A user and password go before the host (`user:password@host:port`).
//! - A use the proxy is set for never goes without it: an address that can't be used, or a proxy that can't be
//!   reached, fails it.
//! - Only this setting is followed - never Windows' proxy settings, nor the environment's (`ALL_PROXY`, `HTTPS_PROXY`),
//!   which ureq would otherwise take up by itself.
//! - With `isolate`, each use goes as a login of its own, made up for this run of Nagare, which Tor takes as a stream
//!   of its own; an address with a login of its own keeps that one.
//! - The proxy is never written to the log, and it lives in a file of its own, `network.json` beside the config, so
//!   that `config.json` can be shared without it. The file exists only while something is set, and is written only
//!   when the panel commits a change. `--test` reads one only from where `NAGARE_NETWORK` points, and writes none.
//!
//! Nagare goes online on Windows only, so elsewhere the panel keeps the settings and nothing routes by them.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use serde_json::{json, Value};

/// What a request is for, which says whether it goes through the proxy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    /// Software Update: GitHub's releases.
    Updates,
    /// The firmware's Download from Sony: Sony's update server.
    Firmware,
}

/// The settings, as `network.json` and the panel hold them.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Network {
    /// The proxy's address; empty for none.
    pub proxy: String,
    pub updates: bool,
    pub firmware: bool,
    pub isolate: bool,
}

impl Default for Network {
    fn default() -> Self {
        Network { proxy: String::new(), updates: true, firmware: true, isolate: false }
    }
}

impl Network {
    /// Whether `what` is set to go through the proxy.
    pub fn routes(&self, what: Use) -> bool {
        let on = match what {
            Use::Updates => self.updates,
            Use::Firmware => self.firmware,
        };
        on && !self.proxy.trim().is_empty()
    }
}

/// What every request follows: the settings as last committed.
static FOLLOWED: RwLock<Option<Network>> = RwLock::new(None);

pub const FILE: &str = "network.json";

fn path() -> Option<PathBuf> {
    crate::config::dir().map(|d| d.join(FILE))
}

/// The settings from `network.json`, or none set; under `--test`, only from where `NAGARE_NETWORK` points.
pub fn load(test: bool) -> Network {
    let read = |at: PathBuf| -> Option<Network> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(at).ok()?).ok()?;
        let d = Network::default();
        let flag = |key: &str, default: bool| v[key].as_bool().unwrap_or(default);
        Some(Network {
            proxy: v["proxy"].as_str().unwrap_or("").trim().to_string(),
            updates: flag("updates", d.updates),
            firmware: flag("firmware", d.firmware),
            isolate: flag("isolate", d.isolate),
        })
    };
    let at = if test { std::env::var_os("NAGARE_NETWORK").map(PathBuf::from) } else { path() };
    at.and_then(read).unwrap_or_default()
}

/// Writes the settings to `network.json` - or, with nothing set, takes the file away.
pub fn save(n: &Network) -> Result<(), String> {
    let p = path().ok_or("no folder for the config")?;
    if *n == Network::default() {
        return match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{FILE}: {e}")),
            _ => Ok(()),
        };
    }
    let text = serde_json::to_string_pretty(&json!({
        "proxy": n.proxy.trim(),
        "updates": n.updates,
        "firmware": n.firmware,
        "isolate": n.isolate,
    }))
    .map_err(|e| e.to_string())?;
    let tmp = p.with_extension("part");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &p)).map_err(|e| format!("{FILE}: {e}"))
}

/// Takes up `n` for every request from now on.
pub fn follow(n: &Network) {
    if let Ok(mut f) = FOLLOWED.write() {
        *f = Some(n.clone());
    }
}

/// Whether `address` can be a proxy: socks5h:// or socks5://, a host and a port, with a user and password if it
/// likes. The error says what is wrong in a sentence, without the address.
pub fn check(address: &str) -> Result<(), &'static str> {
    let address = address.trim();
    let rest = address.strip_prefix("socks5h://").or_else(|| address.strip_prefix("socks5://")).ok_or("A SOCKS5 proxy's address starts with socks5h:// or socks5://.")?;
    if address.contains(char::is_whitespace) {
        return Err("The address can't have spaces in it.");
    }
    let host_port = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    let (host, port) = host_port.rsplit_once(':').ok_or("The address needs a port: socks5h://host:port.")?;
    if host.trim_matches(['[', ']']).is_empty() || host.contains('/') {
        return Err("The address needs a host: socks5h://host:port.");
    }
    port.parse::<u16>().ok().filter(|p| *p != 0).ok_or("The port is a number from 1 to 65535.")?;
    Ok(())
}

/// Whether `address` carries a login of its own.
fn has_login(address: &str) -> bool {
    address.split_once("://").is_some_and(|(_, rest)| rest.contains('@'))
}

/// `address` as `login` (`user:password`).
fn with_login(address: &str, login: &str) -> String {
    let (scheme, rest) = address.split_once("://").unwrap_or(("socks5h", address));
    format!("{scheme}://{login}@{rest}")
}

/// Each use's own login for this run: made up the first time it is asked for.
fn login(what: Use) -> &'static str {
    static LOGINS: OnceLock<[String; 2]> = OnceLock::new();
    let made = LOGINS.get_or_init(|| {
        let random = || -> u64 {
            #[cfg(windows)]
            let bits = {
                let mut b = [0u8; 8];
                let _ = getrandom::fill(&mut b);
                u64::from_le_bytes(b)
            };
            #[cfg(not(windows))]
            let bits = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15);
            bits
        };
        [Use::Updates, Use::Firmware].map(|u| format!("nagare-{u:?}-{:016x}:{:016x}{:016x}", random(), random(), random()).to_lowercase())
    });
    &made[what as usize]
}

/// The address `what` goes through as the settings last committed say: None to go directly, or an error if it should
/// go through a proxy whose address can't be used, so that it fails rather than go without it.
pub fn route_for(what: Use) -> Result<Option<String>, String> {
    let guard = FOLLOWED.read().map_err(|_| "the network settings could not be read".to_string())?;
    let Some(n) = guard.as_ref().filter(|n| n.routes(what)) else { return Ok(None) };
    let address = n.proxy.trim();
    check(address).map_err(|e| format!("the proxy's address can't be used. {e}"))?;
    Ok(Some(if n.isolate && !has_login(address) { with_login(address, login(what)) } else { address.to_string() }))
}

/// The proxy for ureq's agent: `route_for` made ureq's. An agent is always given this - None too - so that ureq never
/// takes a proxy up from the environment.
#[cfg(windows)]
pub fn proxy_for(what: Use) -> Result<Option<ureq::Proxy>, String> {
    // ureq's error would repeat the address: it is left out.
    route_for(what)?.map(|a| ureq::Proxy::new(&a).map_err(|_| "the proxy's address can't be used".to_string())).transpose()
}

/// A request that went through the proxy and failed: said so, as its error alone would not.
pub fn explained(what: Use, error: String) -> String {
    match FOLLOWED.read().ok().and_then(|g| g.as_ref().map(|n| n.routes(what))) {
        Some(true) if !error.contains("proxy") => format!("{error} (through the proxy)"),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert!(check("socks5h://127.0.0.1:9050").is_ok());
        assert!(check("socks5://user:pass@proxy.example:1080").is_ok());
        assert!(check("socks5h://[::1]:9050").is_ok());
        assert!(check("http://127.0.0.1:8080").is_err());
        assert!(check("socks5h://127.0.0.1").is_err());
        assert!(check("socks5h://:9050").is_err());
        assert!(check("socks5h://127.0.0.1:0").is_err());
        assert!(check("socks5h://127.0.0.1:70000").is_err());
        assert!(check("socks5h://127.0.0.1 :9050").is_err());
    }

    #[test]
    fn logins() {
        assert_eq!(with_login("socks5h://127.0.0.1:9050", "a:b"), "socks5h://a:b@127.0.0.1:9050");
        assert!(has_login("socks5://u:p@h:1") && !has_login("socks5://h:1"));
        assert_ne!(login(Use::Updates), login(Use::Firmware));
        assert_eq!(login(Use::Updates), login(Use::Updates));
    }
}
