//! The 24-word recovery phrase. One phrase deterministically re-creates both secrets that
//! make an owner who they are:
//!   * the age post-quantum identity that decrypts the backups, and
//!   * the node key (the node ID friends recognise), so a rebuilt node is the *same* node
//!     and nobody has to re-invite it.
//!
//! Both are derived from the phrase's 256 bits with separate, labelled hashes.

use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};

pub struct Derived {
    /// `AGE-SECRET-KEY-PQ-1...`
    pub identity: String,
    /// `age1pq1...`
    pub recipient: String,
    /// 32-byte ed25519 seed for the iroh node key.
    pub node_key: [u8; 32],
}

fn label(entropy: &[u8], what: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"buddybackup recovery v1/");
    h.update(what.as_bytes());
    h.update(b"/");
    h.update(entropy);
    h.finalize().into()
}

/// A fresh 24-word phrase.
pub fn new_phrase() -> Result<String> {
    let mut e = [0u8; 32];
    getrandom::fill(&mut e).map_err(|e| anyhow!("no randomness available: {e}"))?;
    Ok(bip39::Mnemonic::from_entropy(&e)?.to_string())
}

pub fn derive(phrase: &str) -> Result<Derived> {
    let words: Vec<&str> = phrase.split_whitespace().collect();
    anyhow::ensure!(
        words.len() == 24,
        "a recovery phrase has 24 words (you gave {})",
        words.len()
    );
    let m = bip39::Mnemonic::parse_normalized(&words.join(" ")).map_err(|e| {
        anyhow!("that isn't a valid recovery phrase ({e}). Check each word and its order")
    })?;
    let entropy = m.to_entropy();
    let seed = label(&entropy, "age-identity");
    let hrp = bech32::Hrp::parse("AGE-SECRET-KEY-PQ-").context("hrp")?;
    let identity =
        bech32::encode_upper::<bech32::Bech32>(hrp, &seed).context("encoding the identity")?;
    let id: age::pq::Identity = identity
        .parse()
        .map_err(|e| anyhow!("derived identity rejected: {e}"))?;
    Ok(Derived {
        identity,
        recipient: id.to_public().to_string(),
        node_key: label(&seed, "node-from-identity"),
    })
}

/// Derive the node key from an identity string (so `node init --identity` gives the same
/// node ID as recovering from the phrase would).
pub fn node_key_from_identity(identity: &str) -> Result<[u8; 32]> {
    let (_hrp, data) = bech32::decode(identity.trim()).context("not a valid identity")?;
    anyhow::ensure!(data.len() == 32, "unexpected identity length");
    // The identity seed is itself derived from the phrase; hash it under the node label,
    // so the phrase and the identity file always give the same node ID.
    Ok(label(&data, "node-from-identity"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_same_phrase_always_gives_the_same_keys() {
        let p = new_phrase().unwrap();
        assert_eq!(p.split(' ').count(), 24);
        let (a, b) = (derive(&p).unwrap(), derive(&p).unwrap());
        assert_eq!(a.identity, b.identity);
        assert_eq!(a.recipient, b.recipient);
        assert_eq!(a.node_key, b.node_key);
        assert_ne!(derive(&new_phrase().unwrap()).unwrap().identity, a.identity);
        assert!(a.identity.starts_with("AGE-SECRET-KEY-PQ-1"));
        assert_eq!(node_key_from_identity(&a.identity).unwrap(), a.node_key);
    }
    #[test]
    fn derived_identity_decrypts_what_its_recipient_encrypted() {
        use std::io::{Read, Write};
        let d = derive(&new_phrase().unwrap()).unwrap();
        let rec: age::pq::Recipient = d.recipient.parse().unwrap();
        let id: age::pq::Identity = d.identity.parse().unwrap();
        let mut out = vec![];
        let enc =
            age::Encryptor::with_recipients(std::iter::once(&rec as &dyn age::Recipient)).unwrap();
        let mut w = enc.wrap_output(&mut out).unwrap();
        w.write_all(b"hello").unwrap();
        w.finish().unwrap();
        let mut r = age::Decryptor::new(&out[..])
            .unwrap()
            .decrypt(std::iter::once(&id as &dyn age::Identity))
            .unwrap();
        let mut s = String::new();
        r.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");
    }
    #[test]
    fn bad_phrases_are_refused_clearly() {
        assert!(derive("one two three").is_err());
        let p = new_phrase().unwrap();
        let bad = p.replacen(p.split(' ').next().unwrap(), "zzzz", 1);
        assert!(derive(&bad).is_err());
    }
}
