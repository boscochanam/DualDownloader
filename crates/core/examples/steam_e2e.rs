//! End-to-end harness used by CI (Windows, admin) against real Steam via steamcmd.
//!   steam_e2e proxy <port> <token>   run the Steam boost proxy on every detected link
//!   steam_e2e guard <port> <token>   run the hosts guard (same code path as DualDownloader.exe --steam-guard)
//!   steam_e2e clean                  remove any DualDownloader hosts entry
use dualdl_core::{guard, hosts, links::Links, steam::SteamProxy};
use std::net::SocketAddr;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.first().map(|s| s.as_str()) == Some("clean") {
        guard::clean(&hosts::system_hosts_path())?;
        return Ok(());
    }
    let (mode, port, token) = (a[0].as_str(), a[1].parse::<u16>()?, a[2].clone());
    match mode {
        "proxy" => {
            let links = Links::default();
            links.rescan().await;
            eprintln!("links: {:?}", links.enabled_ips());
            if links.enabled_ips().is_empty() {
                // No link passed detection: say why, and the proxy uses the default route.
                for i in netdev::get_interfaces() {
                    eprintln!(
                        "  if {:?} {:?} up={} gw={} v4={:?}",
                        i.friendly_name,
                        i.description,
                        i.is_up(),
                        i.gateway.is_some(),
                        i.ipv4.iter().map(|n| n.addr()).collect::<Vec<_>>()
                    );
                }
            }
            let p = SteamProxy::start(links, SocketAddr::from(([127, 0, 0, 1], port)), token, None)
                .await?;
            eprintln!("proxy on {}", p.addr);
            std::future::pending::<()>().await;
        }
        "guard" => {
            guard::run(
                &hosts::system_hosts_path(),
                guard::GuardOpts::new(port, token),
            )
            .await?
        }
        _ => anyhow::bail!("usage: steam_e2e proxy|guard <port> <token>"),
    }
    Ok(())
}
