//! Safe edits to the system hosts file.
//!
//! DualDownloader only ever adds or removes ONE line, tagged with [`MARKER`]. Every write is checked:
//! the non-DualDownloader lines after the edit must be exactly the non-DualDownloader lines before it, in order,
//! or nothing is written. The previous bytes are saved next to the file before each write, and
//! the file is read back and compared after it.
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// Kept from the DualDownloader days on purpose: new builds must still find and remove old entries.
pub const MARKER: &str = "# dualdl-steam-boost";
pub const STEAM_NAME: &str = "lancache.steamcontent.com";

pub fn system_hosts_path() -> PathBuf {
    if let Ok(p) = std::env::var("DUALDL_HOSTS_PATH") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        PathBuf::from(root).join(r"System32\drivers\etc\hosts")
    }
    #[cfg(not(windows))]
    PathBuf::from("/etc/hosts")
}

fn is_ours(line: &str) -> bool {
    line.contains(MARKER)
}

fn foreign_lines(s: &str) -> Vec<&str> {
    s.split_inclusive('\n')
        .filter(|l| !is_ours(l))
        .map(|l| l.trim_end_matches(['\r', '\n']))
        .collect()
}

pub fn has_entry(content: &str) -> bool {
    content.split_inclusive('\n').any(is_ours)
}

/// Content with every DualDownloader line removed. Other lines are untouched byte for byte.
pub fn without_entry(content: &str) -> String {
    content
        .split_inclusive('\n')
        .filter(|l| !is_ours(l))
        .collect()
}

/// Content with exactly one DualDownloader line mapping `name` to `ip`, appended at the end.
pub fn with_entry(content: &str, ip: &str, name: &str) -> Result<String> {
    if ip.parse::<std::net::IpAddr>().is_err() {
        bail!("refusing to write invalid IP {ip:?}");
    }
    if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c == '#') {
        bail!("refusing to write invalid name {name:?}");
    }
    let nl = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut out = without_entry(content);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl);
    }
    out.push_str(&format!("{ip} {name} {MARKER}{nl}"));
    Ok(out)
}

/// The invariant every write must satisfy.
pub fn check_safe(before: &str, after: &str) -> Result<()> {
    let (a, b) = (foreign_lines(before), foreign_lines(after));
    if a != b {
        bail!(
            "unsafe hosts edit blocked: {} other lines before, {} after",
            a.len(),
            b.len()
        );
    }
    let ours = after.split_inclusive('\n').filter(|l| is_ours(l)).count();
    if ours > 1 {
        bail!("unsafe hosts edit blocked: {ours} DualDownloader lines");
    }
    Ok(())
}

/// Apply `edit` to the hosts file at `path`. Returns whether the file changed.
pub fn apply(path: &Path, edit: impl Fn(&str) -> Result<String>) -> Result<bool> {
    let bytes = std::fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    let before =
        String::from_utf8(bytes.clone()).context("hosts file is not UTF-8; leaving it alone")?;
    let after = edit(&before)?;
    check_safe(&before, &after)?;
    if after == before {
        return Ok(false);
    }
    let backup = path.with_file_name("hosts.dualdl-backup");
    std::fs::write(&backup, &bytes).context("can't save hosts backup; not editing")?;

    // Write in place (keeps the file's permissions), retrying briefly if antivirus holds it.
    let mut last = None;
    for _ in 0..10 {
        match std::fs::write(path, after.as_bytes()) {
            Ok(()) => {
                last = None;
                break;
            }
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
    }
    if let Some(e) = last {
        return Err(e).context("can't write hosts file");
    }
    let check = std::fs::read(path).unwrap_or_default();
    if check != after.as_bytes() {
        let _ = std::fs::write(path, &bytes);
        bail!("hosts file didn't read back correctly; restored the previous version");
    }
    Ok(true)
}

pub fn add_steam_entry(path: &Path, ip: &str) -> Result<bool> {
    apply(path, |c| with_entry(c, ip, STEAM_NAME))
}

pub fn remove_entries(path: &Path) -> Result<bool> {
    apply(path, |c| Ok(without_entry(c)))
}

pub fn entry_present(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|c| has_entry(&c))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = "# Copyright (c) 1993-2009 Microsoft Corp.\r\n#\r\n# localhost name resolution is handled within DNS itself.\r\n#\t127.0.0.1       localhost\r\n109.94.209.70      fitgirlrepacks.in               # Fake FitGirl site\r\n109.94.209.70      www.fitgirlrepacks.in           # Fake FitGirl site\r\n";

    #[test]
    fn add_then_remove_is_byte_identical() {
        let a = with_entry(REAL, "127.0.0.1", STEAM_NAME).unwrap();
        assert!(has_entry(&a));
        assert!(a.starts_with(REAL));
        assert!(a.ends_with("127.0.0.1 lancache.steamcontent.com # dualdl-steam-boost\r\n"));
        check_safe(REAL, &a).unwrap();
        assert_eq!(without_entry(&a), REAL);
    }

    #[test]
    fn add_is_idempotent() {
        let a = with_entry(REAL, "127.0.0.1", STEAM_NAME).unwrap();
        let b = with_entry(&a, "127.0.0.1", STEAM_NAME).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn no_trailing_newline_and_lf_files() {
        let s = "1.2.3.4 a.example\n5.6.7.8 b.example";
        let a = with_entry(s, "127.0.0.1", STEAM_NAME).unwrap();
        assert_eq!(a, "1.2.3.4 a.example\n5.6.7.8 b.example\n127.0.0.1 lancache.steamcontent.com # dualdl-steam-boost\n");
        check_safe(s, &a).unwrap();
    }

    #[test]
    fn empty_file() {
        let a = with_entry("", "127.0.0.1", STEAM_NAME).unwrap();
        assert_eq!(foreign_lines(&a).len(), 0);
        assert_eq!(without_entry(&a), "");
    }

    #[test]
    fn blocks_dropping_foreign_lines() {
        // The exact failure that emptied a real hosts file once: an edit that drops everything.
        assert!(check_safe(REAL, "").is_err());
        assert!(check_safe(REAL, &REAL.replace("fitgirlrepacks.in ", "x ")).is_err());
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hosts");
        std::fs::write(&p, REAL).unwrap();
        assert!(apply(&p, |_| Ok(String::new())).is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), REAL);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(with_entry(REAL, "not-an-ip", STEAM_NAME).is_err());
        assert!(with_entry(REAL, "127.0.0.1", "a b").is_err());
        assert!(with_entry(REAL, "127.0.0.1", "a#b").is_err());
    }

    #[test]
    fn file_roundtrip_with_backup() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hosts");
        std::fs::write(&p, REAL).unwrap();
        assert!(add_steam_entry(&p, "127.0.0.1").unwrap());
        assert!(entry_present(&p));
        assert!(
            !add_steam_entry(&p, "127.0.0.1").unwrap(),
            "second add is a no-op"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hosts.dualdl-backup")).unwrap(),
            REAL
        );
        assert!(remove_entries(&p).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), REAL.as_bytes());
        assert!(!remove_entries(&p).unwrap());
    }

    #[test]
    fn refuses_non_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("hosts");
        std::fs::write(&p, b"1.2.3.4 a\n\xff\xfe junk\n").unwrap();
        assert!(add_steam_entry(&p, "127.0.0.1").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"1.2.3.4 a\n\xff\xfe junk\n");
    }
}
