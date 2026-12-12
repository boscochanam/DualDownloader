//! Steam boost control in the app: proxy lifecycle, the elevated guard, drain-on-close.
use dualdl_core::{hosts, links::Links, steam::SteamProxy};
use parking_lot::Mutex;
use serde::Serialize;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub const PORT: u16 = 80;
/// Steam counts as "still downloading" if it used the proxy within this many seconds.
pub const BUSY_SECS: u64 = 20;

#[derive(Default)]
pub struct Boost {
    proxy: Mutex<Option<Arc<SteamProxy>>>,
    error: Mutex<Option<String>>,
}

#[derive(Serialize, Clone)]
pub struct BoostView {
    pub on: bool,
    pub entry: bool,
    pub stale: bool,
    pub busy: bool,
    pub requests: u64,
    pub bytes: u64,
    pub error: Option<String>,
}

impl Boost {
    pub fn view(&self) -> BoostView {
        let p = self.proxy.lock().clone().filter(|p| !p.is_stopped());
        let entry = hosts::entry_present(&hosts::system_hosts_path());
        let st = p.as_ref().map(|p| p.stats()).unwrap_or_default();
        BoostView {
            on: p.is_some() && entry,
            entry,
            stale: entry && p.is_none(),
            busy: p
                .as_ref()
                .map(|p| p.active_within(BUSY_SECS))
                .unwrap_or(false),
            requests: st.requests,
            bytes: st.bytes,
            error: self.error.lock().clone(),
        }
    }

    pub fn busy(&self) -> bool {
        self.proxy
            .lock()
            .as_ref()
            .map(|p| !p.is_stopped() && p.active_within(BUSY_SECS))
            .unwrap_or(false)
    }

    pub async fn enable(&self, links: Links) -> Result<(), String> {
        *self.error.lock() = None;
        if self
            .proxy
            .lock()
            .as_ref()
            .map(|p| !p.is_stopped())
            .unwrap_or(false)
        {
            return Ok(());
        }
        let token = token();
        let proxy = SteamProxy::start(
            links,
            SocketAddr::from(([127, 0, 0, 1], PORT)),
            token.clone(),
            None,
        )
        .await
        .map_err(|e| self.fail(e.to_string()))?;
        *self.proxy.lock() = Some(proxy.clone());
        if let Err(e) = elevate(&["--steam-guard".into(), PORT.to_string(), token]) {
            proxy.stop();
            return Err(self.fail(e));
        }
        // The guard adds the entry once it sees our proxy healthy.
        for _ in 0..100 {
            if hosts::entry_present(&hosts::system_hosts_path()) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        proxy.stop();
        Err(self.fail("The helper didn't start. Steam boost stays off.".into()))
    }

    /// Stop serving; the guard removes the hosts entry within ~3 s.
    pub fn disable(&self) {
        if let Some(p) = self.proxy.lock().take() {
            p.stop();
        }
    }

    pub fn fix_stale(&self) -> Result<(), String> {
        elevate(&["--hosts-clean".into()]).map_err(|e| self.fail(e))
    }

    fn fail(&self, e: String) -> String {
        *self.error.lock() = Some(e.clone());
        e
    }
}

pub fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

/// Start this same exe with admin rights (one UAC prompt). Returns Err if the user declines.
fn elevate(args: &[String]) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let arglist = args.iter().map(|a| q(a)).collect::<Vec<_>>().join(",");
        let script = format!(
            "$ErrorActionPreference='Stop'; try {{ Start-Process -FilePath {} -ArgumentList {} -Verb RunAs -WindowStyle Hidden; exit 0 }} catch {{ exit 1 }}",
            q(&exe.to_string_lossy()),
            arglist
        );
        let st = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .creation_flags(0x0800_0000)
            .status()
            .map_err(|e| e.to_string())?;
        if st.success() {
            Ok(())
        } else {
            Err("Admin approval was declined, so Steam boost stays off.".into())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        Err("Steam boost is Windows-only".into())
    }
}

/// Handle `--steam-guard` / `--hosts-clean` before any window exists. Returns true if handled.
pub fn run_cli_mode() -> bool {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(|s| s.as_str()) {
        Some("--steam-guard") if a.len() >= 3 => {
            let port: u16 = a[1].parse().unwrap_or(PORT);
            let token = a[2].clone();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("rt");
            let _ = rt.block_on(dualdl_core::guard::run(
                &hosts::system_hosts_path(),
                dualdl_core::guard::GuardOpts::new(port, token),
            ));
            true
        }
        Some("--hosts-clean") => {
            let _ = dualdl_core::guard::clean(&hosts::system_hosts_path());
            true
        }
        _ => false,
    }
}
