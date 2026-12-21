//! Signed releases. Every machine installs a release binary only if it carries a signature by
//! one of the keys below, made over the release tag, the CPU architecture and the binary's
//! sha256. The checksum file on GitHub only proves the download wasn't damaged; the signature
//! proves who built it, so a stolen GitHub account can't push code to every friend's server.
//!
//! The private key never goes near GitHub: CI builds a draft release, the maintainer signs it
//! on their own machine (`scripts/sign-release.sh`) and publishes it. Machines only ever look at
//! the newest *published* release, so they never see an unsigned one.

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use std::path::{Path, PathBuf};

/// Public keys (hex) whose release signatures are accepted. A list, so a key can be rotated:
/// add the new one, release, then drop the old one a few releases later.
pub const RELEASE_KEYS: &[&str] =
    &["4e34edeeb3a17f39c5f10aa91b0d5cb35031fba58b58a7d579d5c92974b78288"];

/// The exact bytes a release signature covers. Binding the tag and architecture stops an old
/// (or other-architecture) signed binary from being passed off as a new release.
pub fn message(tag: &str, arch: &str, sha256: &str) -> Vec<u8> {
    format!("buddybackup release v1\n{tag}\n{arch}\n{sha256}\n").into_bytes()
}

fn parse_key(hex_key: &str) -> Result<VerifyingKey> {
    let b: [u8; 32] = hex::decode(hex_key.trim())
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("a release key must be 64 hex characters")?;
    VerifyingKey::from_bytes(&b).map_err(|e| anyhow::anyhow!("bad release key: {e}"))
}

/// The keys this binary trusts. Test builds (debug) may be given another one in
/// `BB_RELEASE_PUBKEY`; release builds never read it.
fn trusted() -> Result<Vec<VerifyingKey>> {
    if cfg!(debug_assertions) {
        if let Ok(k) = std::env::var("BB_RELEASE_PUBKEY") {
            return Ok(vec![parse_key(&k)?]);
        }
    }
    RELEASE_KEYS.iter().map(|k| parse_key(k)).collect()
}

/// Check a release signature (hex, as in the `.sig` file).
pub fn verify(tag: &str, arch: &str, sha256: &str, sig_text: &str) -> Result<()> {
    let b: [u8; 64] = hex::decode(sig_text.split_whitespace().next().unwrap_or(""))
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("the release's signature file is damaged")?;
    let sig = Signature::from_bytes(&b);
    let msg = message(tag, arch, sha256);
    for k in trusted()? {
        if k.verify_strict(&msg, &sig).is_ok() {
            return Ok(());
        }
    }
    bail!("the release {tag} for {arch} isn't signed by the buddybackup release key; not installing it")
}

/// Make a new signing key: the secret goes to `out` (readable only by you), the public half
/// is returned (put it in `RELEASE_KEYS`).
pub fn keygen(out: &Path) -> Result<String> {
    ensure!(
        !out.exists(),
        "{} already exists; not overwriting a signing key",
        out.display()
    );
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let key = SigningKey::from_bytes(&secret);
    if let Some(d) = out.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::home::write_private(out, &format!("{}\n", hex::encode(secret)))?;
    Ok(hex::encode(key.verifying_key().to_bytes()))
}

fn load_key(path: &Path) -> Result<SigningKey> {
    let t = std::fs::read_to_string(path)
        .with_context(|| format!("reading the signing key {}", path.display()))?;
    let b: [u8; 32] = hex::decode(t.trim())
        .ok()
        .and_then(|v| v.try_into().ok())
        .context("the signing key file is damaged")?;
    Ok(SigningKey::from_bytes(&b))
}

/// The architecture a release file is for, from its name (`bb-x86_64-linux` -> `x86_64`).
pub fn arch_of(file: &Path) -> Result<String> {
    let n = file
        .file_name()
        .and_then(|n| n.to_str())
        .context("odd file name")?;
    let arch = n
        .strip_prefix("bb-")
        .and_then(|r| r.strip_suffix("-linux"))
        .context("release files are named bb-<arch>-linux")?;
    ensure!(
        !arch.is_empty() && arch.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "odd architecture in {n}"
    );
    Ok(arch.to_string())
}

/// Sign release binaries: writes `<file>.sig` beside each. Refuses a key this build doesn't
/// trust, so a release can't go out signed by a key nobody will accept.
pub fn sign(key: &Path, tag: &str, files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    ensure!(
        tag.starts_with('v')
            && tag[1..].split('.').count() == 3
            && tag[1..].split('.').all(|x| x.parse::<u64>().is_ok()),
        "the tag should look like v1.2.3"
    );
    let k = load_key(key)?;
    let public = k.verifying_key();
    ensure!(
        trusted()?.contains(&public),
        "this key ({}) isn't one of the release keys built into bb; machines would refuse what it signs",
        hex::encode(public.to_bytes())
    );
    let mut out = vec![];
    for f in files {
        let arch = arch_of(f)?;
        let (sha, _) = bb_core::store::sha256_file(f)?;
        let sig = k.sign(&message(tag, &arch, &sha));
        let p = PathBuf::from(format!("{}.sig", f.display()));
        std::fs::write(&p, format!("{}\n", hex::encode(sig.to_bytes())))?;
        verify(tag, &arch, &sha, &hex::encode(sig.to_bytes()))?;
        out.push(p);
    }
    Ok(out)
}

/// Check a downloaded release binary against its `.sig` file.
pub fn verify_file(tag: &str, file: &Path) -> Result<()> {
    let arch = arch_of(file)?;
    let (sha, _) = bb_core::store::sha256_file(file)?;
    let sig = std::fs::read_to_string(format!("{}.sig", file.display()))
        .context("the release has no signature file")?;
    verify(tag, &arch, &sha, &sig)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signatures_bind_tag_arch_and_hash() {
        let k = SigningKey::from_bytes(&[7u8; 32]);
        let pubhex = hex::encode(k.verifying_key().to_bytes());
        let sig = hex::encode(k.sign(&message("v1.2.3", "x86_64", "ab")).to_bytes());
        let ok = |tag: &str, arch: &str, sha: &str| {
            let key = parse_key(&pubhex).unwrap();
            let b: [u8; 64] = hex::decode(&sig).unwrap().try_into().unwrap();
            key.verify_strict(&message(tag, arch, sha), &Signature::from_bytes(&b))
                .is_ok()
        };
        assert!(ok("v1.2.3", "x86_64", "ab"));
        assert!(
            !ok("v1.2.4", "x86_64", "ab"),
            "an old signature can't be reused for a new tag"
        );
        assert!(
            !ok("v1.2.3", "aarch64", "ab"),
            "or for another architecture"
        );
        assert!(!ok("v1.2.3", "x86_64", "cd"), "or for other bytes");
    }
    #[test]
    fn built_in_keys_parse() {
        for k in RELEASE_KEYS {
            parse_key(k).expect("every built-in release key is valid");
        }
    }
    #[test]
    fn arch_comes_from_the_file_name() {
        assert_eq!(
            arch_of(Path::new("/x/bb-aarch64-linux")).unwrap(),
            "aarch64"
        );
        assert!(arch_of(Path::new("/x/bb")).is_err());
    }
}
