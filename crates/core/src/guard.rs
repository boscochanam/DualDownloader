//! The elevated guard that owns the hosts entry.
//!
//! Steam does NOT fall back to its CDN when the cache address stops answering (it retries the
//! cache until restarted), so the entry must exist only while DualDownloader's proxy is alive. The guard
//! adds the entry, checks the proxy's health every second, and removes the entry after three
//! failed checks: when boost is switched off, when DualDownloader exits, or when it crashes.
use crate::hosts;
use crate::steam::health;
use anyhow::Result;
use std::path::Path;
use std::time::Duration;

pub struct GuardOpts {
    pub port: u16,
    pub token: String,
    pub ip: String,
    pub interval: Duration,
    pub misses: u32,
}

impl GuardOpts {
    pub fn new(port: u16, token: String) -> Self {
        GuardOpts {
            port,
            token,
            ip: "127.0.0.1".into(),
            interval: Duration::from_secs(1),
            misses: 3,
        }
    }
}

pub fn flush_dns() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("ipconfig")
            .arg("/flushdns")
            .creation_flags(0x0800_0000)
            .status();
    }
}

/// Runs until the proxy goes away. Returns after the entry is removed.
pub async fn run(path: &Path, o: GuardOpts) -> Result<()> {
    // Never add the entry unless our proxy is already up.
    if !health(o.port, &o.token).await {
        anyhow::bail!("proxy isn't answering; not adding the hosts entry");
    }
    hosts::add_steam_entry(path, &o.ip)?;
    flush_dns();
    let mut misses = 0;
    while misses < o.misses {
        tokio::time::sleep(o.interval).await;
        if health(o.port, &o.token).await {
            misses = 0;
        } else {
            misses += 1;
        }
    }
    let r = hosts::remove_entries(path);
    flush_dns();
    r.map(|_| ())
}

/// Remove any leftover entry (e.g. after a power cut while boost was on).
pub fn clean(path: &Path) -> Result<bool> {
    let r = hosts::remove_entries(path);
    flush_dns();
    r
}
