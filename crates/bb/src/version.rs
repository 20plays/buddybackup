//! This binary's version. Stored in a fixed-size, marked byte block so that tests (and only
//! tests) can make a "newer" copy of the binary by patching those bytes; real builds always
//! carry the Cargo version.

const fn block(v: &str) -> [u8; 40] {
    let mut out = [0u8; 40];
    let m = b"@@bbver:";
    let mut i = 0;
    while i < m.len() {
        out[i] = m[i];
        i += 1;
    }
    let b = v.as_bytes();
    let mut j = 0;
    while j < b.len() && j < 24 {
        out[i + j] = b[j];
        j += 1;
    }
    out
}

#[used]
static VERSION_BLOCK: [u8; 40] = block(env!("CARGO_PKG_VERSION"));

pub fn current() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let b = std::hint::black_box(&VERSION_BLOCK);
        let s = &b[8..];
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf8_lossy(&s[..end]).trim().to_string()
    })
}

/// "x86_64-linux-musl" style label; an update must come from a binary for the same target.
pub fn target() -> String {
    let env = if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    };
    format!(
        "{}-{}-{}",
        std::env::consts::ARCH,
        std::env::consts::OS,
        env
    )
}

/// "v1.2.3" -> [1, 2, 3]. Unparseable parts count as 0.
pub fn parse_parts(s: &str) -> Vec<u64> {
    s.split('.')
        .map(|x| x.trim_start_matches('v').parse().unwrap_or(0))
        .collect()
}

/// Compare "1.2.3" style versions. Unparseable parts count as 0.
pub fn cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let p = parse_parts;
    let (mut x, mut y) = (p(a), p(b));
    let n = x.len().max(y.len());
    x.resize(n, 0);
    y.resize(n, 0);
    x.cmp(&y)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn versions_compare_numerically() {
        assert_eq!(cmp("0.10.0", "0.9.9"), std::cmp::Ordering::Greater);
        assert_eq!(cmp("1.0", "1.0.0"), std::cmp::Ordering::Equal);
        assert_eq!(cmp("0.1.0", "0.1.1"), std::cmp::Ordering::Less);
    }
    #[test]
    fn reports_cargo_version() {
        assert_eq!(current(), env!("CARGO_PKG_VERSION"));
    }
}
