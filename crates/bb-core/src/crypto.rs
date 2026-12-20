//! age encryption. Uses age's post-quantum keys (`age1pq1...` / `AGE-SECRET-KEY-PQ-1...`)
//! because backups are meant to stay confidential for years.

use age::secrecy::ExposeSecret;
use anyhow::{anyhow, Context, Result};
use std::path::Path;

pub struct KeyPair {
    pub identity: String,
    pub recipient: String,
}

pub fn generate() -> KeyPair {
    let id = age::pq::Identity::generate();
    KeyPair {
        identity: id.to_string().expose_secret().to_string(),
        recipient: id.to_public().to_string(),
    }
}

pub fn parse_recipient(s: &str) -> Result<age::pq::Recipient> {
    s.trim()
        .parse::<age::pq::Recipient>()
        .map_err(|e| anyhow!("invalid age recipient: {e}"))
}

pub fn parse_identity(s: &str) -> Result<age::pq::Identity> {
    s.trim()
        .parse::<age::pq::Identity>()
        .map_err(|e| anyhow!("invalid age identity: {e}"))
}

/// Read an identity file: `#` comment lines are ignored; the first key line is used.
pub fn read_identity_file(path: &Path) -> Result<age::pq::Identity> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading identity file {}", path.display()))?;
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .ok_or_else(|| anyhow!("no key found in {}", path.display()))?;
    parse_identity(line)
}

/// Write a new identity file (mode 0600) containing the secret key and the public recipient.
pub fn write_identity_file(path: &Path, kp: &KeyPair) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    let mut f = opts.open(path).with_context(|| {
        format!(
            "creating {} (refusing to overwrite an existing file)",
            path.display()
        )
    })?;
    writeln!(
        f,
        "# buddybackup identity. KEEP SECRET: anyone with this can decrypt your backups."
    )?;
    writeln!(f, "# public key: {}", kp.recipient)?;
    writeln!(f, "{}", kp.identity)?;
    f.sync_all()?;
    Ok(())
}

/// Encrypt a small piece of data (in memory) to a recipient.
pub fn encrypt_bytes(recipient: &age::pq::Recipient, data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let enc = age::Encryptor::with_recipients(std::iter::once(recipient as &dyn age::Recipient))
        .map_err(|e| anyhow!("age: {e}"))?;
    let mut out = vec![];
    let mut w = enc.wrap_output(&mut out)?;
    w.write_all(data)?;
    w.finish()?;
    Ok(out)
}

/// Decrypt what `encrypt_bytes` made.
pub fn decrypt_bytes(identity: &age::pq::Identity, data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read;
    let dec = age::Decryptor::new(data).map_err(|e| anyhow!("not encrypted data: {e}"))?;
    let mut r = dec
        .decrypt(std::iter::once(identity as &dyn age::Identity))
        .map_err(|e| anyhow!("can't decrypt: {e}"))?;
    let mut out = vec![];
    r.read_to_end(&mut out)?;
    Ok(out)
}

/// Pull the public key out of an identity file's `# public key:` comment.
pub fn recipient_from_identity_file(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path)?;
    text.lines()
        .find_map(|l| {
            l.strip_prefix("# public key:")
                .map(|r| r.trim().to_string())
        })
        .ok_or_else(|| anyhow!("no `# public key:` line in {}", path.display()))
}
