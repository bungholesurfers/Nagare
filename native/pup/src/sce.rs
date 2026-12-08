//! The packages in `update_files.tar` - `dev_flash_NNN.tar.aa.<date>` and the rest - are Certified Files ("SCE\0"):
//! a header, an encryption root header, certification data, then the segments. Read as psdevwiki's Certified File
//! and SELF pages lay them out (big-endian throughout):
//!
//! - the header (0x20 bytes): magic, version, attribute (the key revision), category (3 for a package), the size of
//!   an extended header (none for packages), the header's length and the data's;
//! - the encryption root header (0x40 bytes, after it): AES-256-CBC under the package key, it holds the key and the IV
//!   that open the rest of the header;
//! - the certification data, from 0x60 to the header's end, one AES-128-CTR stream under them: a header (the
//!   signature's offset, the numbers of segments and attributes), each segment's certification (where it lies, how
//!   it is encrypted, compressed and signed), and the attributes - 16-byte slots the segments name for their key,
//!   their IV and their HMAC (a hash in two slots, its key in the next four);
//! - each segment: AES-128-CTR under its own key and IV, its HMAC-SHA1 over what that gives, then zlib.
//!
//! The ECDSA signature over the header is not checked: the update file's own hash, against Nagare's list of Sony's
//! releases, is what says it is Sony's.

use aes::{Aes128, Aes256};
use cbc::cipher::{BlockModeDecrypt, KeyIvInit, StreamCipher};

const MAGIC: u32 = 0x5343_4500;
const CATEGORY_PACKAGE: u16 = 3;
const ENC_NONE: u32 = 1;
const ENC_AES128_CTR: u32 = 3;
const COMP_ZLIB: u32 = 2;
const SIGN_HMAC_SHA1: u32 = 2;
/// The most a segment inflates to: more than the whole of dev_flash, so that an update file that is not Sony's cannot
/// ask for more than the machine has.
const SEGMENT_MAX: usize = 256 << 20;

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

/// A segment's certification, as the header gives it.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub offset: u64,
    pub size: u64,
    pub kind: u32,
    pub id: u32,
    sign_algorithm: u32,
    sign_idx: u32,
    enc_algorithm: u32,
    key_idx: u32,
    iv_idx: u32,
    comp_algorithm: u32,
}

/// The package under `erk` and `riv` (its key revision's), opened: each segment's contents, decrypted, checked
/// against its HMAC and inflated, in the header's order.
pub fn open(pkg: &[u8], erk: &[u8; 32], riv: &[u8; 16]) -> Result<Vec<(Segment, Vec<u8>)>, String> {
    if pkg.len() < 0x80 || be32(pkg, 0) != MAGIC {
        return Err("not a signed package".into());
    }
    let category = be16(pkg, 0x0A);
    if category != CATEGORY_PACKAGE {
        return Err(format!("a Certified File of category {category}, not a package"));
    }
    let root = 0x20 + be32(pkg, 0x0C) as usize;
    let header_len = be64(pkg, 0x10) as usize;
    if header_len > pkg.len() || root + 0x40 + 0x20 > header_len {
        return Err(format!("a header of {header_len:#x} bytes in {:#x}", pkg.len()));
    }

    // The encryption root header: its key and IV, each followed by sixteen bytes of zeros - which is how a wrong
    // package key shows.
    let mut keys = [0u8; 0x40];
    keys.copy_from_slice(&pkg[root..root + 0x40]);
    cbc::Decryptor::<Aes256>::new_from_slices(erk, riv)
        .map_err(|e| e.to_string())?
        .decrypt_padded::<cbc::cipher::block_padding::NoPadding>(&mut keys)
        .map_err(|e| e.to_string())?;
    if keys[0x10..0x20].iter().chain(&keys[0x30..0x40]).any(|&b| b != 0) {
        return Err("the package key does not open it".into());
    }

    let mut cert = pkg[root + 0x40..header_len].to_vec();
    ctr::Ctr128BE::<Aes128>::new_from_slices(&keys[..0x10], &keys[0x20..0x30])
        .map_err(|e| e.to_string())?
        .apply_keystream(&mut cert);
    let segments = be32(&cert, 0x0C) as usize;
    let attributes = be32(&cert, 0x10) as usize;
    let attr_at = 0x20 + segments * 0x30;
    if segments == 0 || attr_at + attributes * 0x10 > cert.len() {
        return Err(format!("{segments} segments and {attributes} attributes in a header of {:#x}", cert.len()));
    }
    let attr = |i: u32| -> Result<&[u8], String> {
        let i = i as usize;
        if i >= attributes {
            return Err(format!("attribute {i} of {attributes}"));
        }
        Ok(&cert[attr_at + i * 0x10..attr_at + (i + 1) * 0x10])
    };
    // A run of `n` slots from `i`: a hash, or a key.
    let run = |i: u32, n: usize| -> Result<Vec<u8>, String> {
        (0..n as u32).map(|k| attr(i.saturating_add(k))).collect::<Result<Vec<_>, _>>().map(|s| s.concat())
    };

    let mut out = Vec::with_capacity(segments);
    for s in 0..segments {
        let e = &cert[0x20 + s * 0x30..0x20 + (s + 1) * 0x30];
        let seg = Segment {
            offset: be64(e, 0x00),
            size: be64(e, 0x08),
            kind: be32(e, 0x10),
            id: be32(e, 0x14),
            sign_algorithm: be32(e, 0x18),
            sign_idx: be32(e, 0x1C),
            enc_algorithm: be32(e, 0x20),
            key_idx: be32(e, 0x24),
            iv_idx: be32(e, 0x28),
            comp_algorithm: be32(e, 0x2C),
        };
        let (from, to) = (seg.offset as usize, seg.offset.saturating_add(seg.size) as usize);
        let mut data = pkg.get(from..to).ok_or_else(|| format!("segment {s} runs past the package"))?.to_vec();
        match seg.enc_algorithm {
            ENC_NONE => {}
            ENC_AES128_CTR => {
                ctr::Ctr128BE::<Aes128>::new_from_slices(attr(seg.key_idx)?, attr(seg.iv_idx)?)
                    .map_err(|e| e.to_string())?
                    .apply_keystream(&mut data);
            }
            other => return Err(format!("segment {s}: encryption {other}, which Nagare does not read")),
        }
        if seg.sign_algorithm == SIGN_HMAC_SHA1 {
            use hmac::{Hmac, KeyInit, Mac};
            let hash = run(seg.sign_idx, 2)?;
            let key = run(seg.sign_idx.saturating_add(2), 4)?;
            let mut m = Hmac::<sha1::Sha1>::new_from_slice(&key).expect("any key length");
            m.update(&data);
            if m.finalize().into_bytes()[..] != hash[..20] {
                return Err(format!("segment {s} is not what its header signed"));
            }
        }
        if seg.comp_algorithm == COMP_ZLIB {
            data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, SEGMENT_MAX).map_err(|e| format!("segment {s}: {e:?}"))?;
        }
        out.push((seg, data));
    }
    Ok(out)
}
