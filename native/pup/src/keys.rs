//! The keys the update file is read with, as psdevwiki's Keys page publishes them.

/// "PS3 PUP HMAC": the update file's HMAC-SHA1 key, from the software update plugin. It checks that the file came
/// through whole; as it is public, it says nothing of who made it.
pub const PUP_HMAC: [u8; 64] = hex(
    "F491AD94C6811096915FD5D24481AEDCEDEDBE6BE513724DD8F7B691E88A38F4B5162BFBECBE3A62185DD7C94DA2225ADA3FBFCE555B9EA9649829EB30CE8366",
);

/// "Spu Pkg Rvk Verifier", 0.60~3.55, key revision 0: the packages' key and IV. From 3.56 Sony kept the old format
/// and key for the packages, so that older consoles can still install an update, and put a header under a new key
/// beside them (`spkg_hdr.tar`), which Nagare does not need.
pub const PKG_ERK: [u8; 32] = hex("A97818BD193A67A16FE83A855E1BE9FB5640938D4DBCB2CB52C5A2F8B02B1031");
pub const PKG_RIV: [u8; 16] = hex("4ACEF01224FBEEDF8245F8FF10211E6E");

const fn hex<const N: usize>(s: &str) -> [u8; N] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'A'..=b'F' => c - b'A' + 10,
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not hex"),
        }
    }
    let b = s.as_bytes();
    assert!(b.len() == 2 * N, "the wrong length");
    let mut out = [0u8; N];
    let mut i = 0;
    while i < N {
        out[i] = nibble(b[2 * i]) << 4 | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}
