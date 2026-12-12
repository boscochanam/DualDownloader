mod common;
use common::*;
use dualdl_core::links::Links;
use dualdl_core::steam::{health, SteamProxy};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

async fn proxy(links: Vec<Ipv4Addr>, origin: &Origin) -> std::sync::Arc<SteamProxy> {
    SteamProxy::start(
        Links::manual(links),
        SocketAddr::from(([127, 0, 0, 1], 0)),
        "tok123".into(),
        Some(origin.addr),
    )
    .await
    .unwrap()
}

async fn get(p: &SteamProxy, host: &str, path: &str) -> (u16, Vec<u8>) {
    let r = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{}{path}", p.addr))
        .header("host", host)
        .header("x-steam-proxy", "LANCache")
        .header("user-agent", "Valve/Steam HTTP Client 1.0")
        .send()
        .await
        .unwrap();
    let s = r.status().as_u16();
    (s, r.bytes().await.unwrap().to_vec())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwards_steam_chunks_exactly_across_links() {
    let origin = start(Opts {
        per_path: true,
        ..Default::default()
    })
    .await;
    let links = two_links();
    let p = proxy(links.clone(), &origin).await;
    let hosts = [
        "cache2-sgp1.steamcontent.com",
        "google2.cdn.steampipe.steamcontent.com",
    ];
    let mut tasks = Vec::new();
    for i in 0..48 {
        let p = p.clone();
        tasks.push(tokio::spawn(async move {
            let path = format!("/depot/1004/chunk/{i:040x}");
            let (s, b) = get(&p, hosts[i % 2], &path).await;
            assert_eq!(s, 200);
            assert_eq!(sha(&b), sha(&chunk_for(&path)), "chunk {i} corrupted");
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let seen = origin.seen.lock();
    assert_eq!(seen.requests.len(), 48);
    for (_, host, _, h) in &seen.requests {
        assert!(
            hosts.contains(&host.split(':').next().unwrap()),
            "upstream got Host {host}"
        );
        assert_eq!(h.get("x-steam-proxy").map(|s| s.as_str()), Some("LANCache"));
        assert_eq!(
            h.get("user-agent").map(|s| s.as_str()),
            Some("Valve/Steam HTTP Client 1.0")
        );
    }
    if links.len() > 1 {
        for ip in &links {
            let b = *seen.bytes_by_ip.get(&IpAddr::V4(*ip)).unwrap_or(&0);
            assert!(b > 4 * 900 * 1024, "link {ip} carried only {b} bytes");
        }
    }
    let st = p.stats();
    assert_eq!(st.requests, 48);
    assert_eq!(st.errors, 0);
}

#[tokio::test]
async fn refuses_everything_that_is_not_steam_content() {
    let origin = start(Opts {
        per_path: true,
        ..Default::default()
    })
    .await;
    let p = proxy(two_links(), &origin).await;
    for host in [
        "example.com",
        "lancache.steamcontent.com",
        "steamcontent.com.evil.net",
    ] {
        let (s, _) = get(&p, host, "/depot/1/chunk/aa").await;
        assert_eq!(s, 403, "{host}");
    }
    assert!(
        origin.seen.lock().requests.is_empty(),
        "a refused request reached the origin"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retries_on_the_other_link_when_one_is_dead() {
    let origin = start(Opts {
        per_path: true,
        ..Default::default()
    })
    .await;
    let p = proxy(
        vec![Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::LOCALHOST],
        &origin,
    )
    .await;
    for i in 0..10 {
        let path = format!("/depot/9/chunk/{i}");
        let (s, b) = get(&p, "cache1-test.steamcontent.com", &path).await;
        assert_eq!(s, 200);
        assert_eq!(sha(&b), sha(&chunk_for(&path)));
    }
}

#[tokio::test]
async fn health_check_matches_token_and_stops() {
    let origin = start(Opts::default()).await;
    let p = proxy(two_links(), &origin).await;
    let port = p.addr.port();
    assert!(health(port, "tok123").await);
    assert!(!health(port, "wrong").await);
    p.stop();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!health(port, "tok123").await);
}
