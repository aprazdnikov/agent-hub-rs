//! Release trust is pinned at build time, never supplied by a download.
use super::{GitHub, Source, UpdateError};
use crate::updates::{Offer, Target, sha256_hex};
use serde::Deserialize;

pub(crate) const SOURCE: &str = "https://github.com/aprazdnikov/agent-hub-rs";
const MANIFEST: &str = "agent-hub-manifest.json";

pub(super) fn pin() -> Option<[u8; 32]> {
    parse_pin(option_env!("AGENT_HUB_RELEASE_PUBLIC_KEY")?)
}

fn parse_pin(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')) {
        return None;
    }
    let mut key = [0; 32];
    for (out, pair) in key.iter_mut().zip(hex.as_bytes().as_chunks::<2>().0) {
        *out = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    (key != [0; 32]).then_some(key)
}

#[test]
fn strict_pin() {
    for bad in ["00", "AA", "+1", " a", "zz", "0"] {
        assert!(parse_pin(&bad.repeat(32)).is_none());
    }
    assert_eq!(parse_pin(&"af".repeat(32)), Some([175; 32]));
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    version: String,
    source: String,
    revision: String,
    artifacts: Vec<Asset>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    target: String,
    kind: String,
    name: String,
    size: usize,
    sha256: String,
    ipc: Vec<String>,
}

fn trusted(
    key: &[u8; 32],
    bytes: &[u8],
    signature: &[u8],
    version: &str,
    target: Target,
    binary: &[u8],
) -> bool {
    use ring::signature::{ED25519, UnparsedPublicKey};
    if UnparsedPublicKey::new(&ED25519, key).verify(bytes, signature).is_err() {
        return false;
    }
    let Ok(data) = serde_json::from_slice::<Manifest>(bytes) else { return false };
    let mut selected =
        data.artifacts.iter().filter(|a| a.target == target.triple() && a.kind == "binary");
    let Some(asset) = selected.next() else { return false };
    data.schema == 1
        && data.source == SOURCE
        && data.version == version
        && data.revision.len() == 40
        && data.revision.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        && selected.next().is_none()
        && asset.name == target.binary()
        && data.artifacts.iter().filter(|a| a.name == asset.name).count() == 1
        && !binary.is_empty()
        && asset.size == binary.len()
        && asset.sha256 == sha256_hex(binary)
        && (target != Target::LinuxX64 || asset.ipc.iter().any(|v| v == "1.9"))
}

pub(super) async fn authenticate(
    source: &GitHub,
    offer: &Offer,
    target: Target,
    binary: &[u8],
) -> Result<(), UpdateError> {
    let fail = || UpdateError::Download("Не подтверждена подпись или версия поставки".into());
    let key = pin().ok_or_else(fail)?;
    let base = format!("{SOURCE}/releases/download/v{}/", offer.version);
    if offer.binary != format!("{base}{}", target.binary())
        || offer.checksum != format!("{}.sha256", offer.binary)
    {
        return Err(fail());
    }
    let bytes = source.download(format!("{base}{MANIFEST}"), 65536).await?;
    let signature = source.download(format!("{base}{MANIFEST}.sig"), 64).await?;
    if !trusted(&key, &bytes, &signature, &offer.version.to_string(), target, binary) {
        return Err(fail());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    #[test]
    fn exact_release_only() {
        let pair = Ed25519KeyPair::from_seed_unchecked(&[42; 32]).unwrap();
        let key = pair.public_key().as_ref().try_into().unwrap();
        let target = Target::LinuxX64;
        let asset = serde_json::json!({"target":target.triple(),"kind":"binary","name":target.binary(),"size":3,"sha256":sha256_hex(b"bin"),"ipc":["1.9"]});
        let mut data = serde_json::json!({"schema":1,"version":"1.6.1","source":SOURCE,"revision":"a".repeat(40),"artifacts":[asset]});
        let raw = data.to_string();
        let bytes = raw.as_bytes();
        let sig = pair.sign(bytes);
        let check = |m: &[u8], s: &[u8], t, b: &[u8]| trusted(&key, m, s, "1.6.1", t, b);
        assert!(check(bytes, sig.as_ref(), target, b"bin"));
        assert!(!check(bytes, sig.as_ref(), target, b"bad"));
        assert!(!check(bytes, sig.as_ref(), Target::MacArm, b"bin"));
        assert!(!check(bytes, &[0; 64], target, b"bin"));
        assert!(!check(format!("{raw}\n").as_bytes(), sig.as_ref(), target, b"bin"));
        data["artifacts"].as_array_mut().unwrap().push(asset);
        let duplicate = data.to_string();
        assert!(!check(
            duplicate.as_bytes(),
            pair.sign(duplicate.as_bytes()).as_ref(),
            target,
            b"bin"
        ));
    }
}
