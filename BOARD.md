# DualDownloader board (live state)

## v1.0 release (Bosco 2026-12-12): renamed DualDL -> DualDownloader
- [x] Commit flow + scroll fixes; rename (title, exe, folders with DualDL fallback, mutex, UA, workflows); README
- [ ] Logo: options page, Bosco picks; then icon.ico/png
- [ ] 60 fps footage of it working + launch-speed clip (near-instant open)
- [ ] Tag v1.0.0 (release.yml builds DualDownloader.exe) after Bosco OKs push


Goal (Bosco 2026-12-12): D2 Fluent+ribbons UI, Steam boost (safe route = lancache-style local proxy), good CI/CD that tests it.
Port (2026-12-12): Tauri/WebView2 shell -> native Slint window (winit + CPU renderer), because the .exe took ~0.7 s to paint.

## Plan
1. [x] Experiment on Chanam: does Steam (steamcmd) accept 127.0.0.1 as lancache? Host header shape? Fallback when proxy down?
2. [x] Restructure into workspace: crates/core (links, http engine, steam proxy, hosts) + app (Slint UI, torrent, guard CLI)
3. [x] Steam proxy (allowlisted Steam hosts, local clients only, per-request link balancing, retry on other link)
4. [x] Hosts toggle via elevated self-invoke (--steam-guard / --hosts-clean), marker comment, idempotent
5. [x] D2 UI + Steam boost card, ported to Slint (app/ui/app.slint + app/src/view.rs)
6. [x] Tests: engine (multi-loopback, ranges/no-ranges/flaky), steam proxy (fake CDN), hosts editor; old Playwright web-UI smoke deleted with the page
7. [x] CI: ubuntu core tests + Slint app clippy, windows build, windows steam-e2e (steamcmd anonymous via proxy + fallback), release on tag
8. [x] Port pushed to origin/main; CI main run 48997527793 green (Core Linux + App Linux). windows.yml run 48997751441: real-steamcmd boost job PASSED (4m25s); Windows tests job failed on a flaky balance assert (fixed locally, not pushed).
9. [~] New exe installed on Chanam at %LOCALAPPDATA%\Programs\DualDL\DualDL.exe (old Tauri build kept as DualDL.tauri.exe); Bosco testing the hover fix + crash log, real Steam toggle still needs one click in the app

## Findings
- ctrl.blog: Steam looks up lancache.steamcontent.com, sends plain HTTP with real CDN Host header; bypasses cache if unreachable/erroring.
- 2026-12-12 19:2x experiment (steamcmd app 1007, anonymous): 127.0.0.1 accepted as lancache. Requests: Host = real CDN (cacheN-sgp1.steamcontent.com, google2/alibaba/fastly.cdn.steampipe.steamcontent.com), path /depot/<id>/chunk|manifest/..., headers x-steam-proxy: LANCache, x-sls-https: enable, UA "Valve/Steam HTTP Client 1.0". 70 requests, Success.
- FALLBACK DOES NOT WORK: with proxy down + entry present, steamcmd retried 127.0.0.1 for minutes, never went direct; and it does not re-resolve after the entry is removed (needs restart). => entry must only exist while proxy is alive (elevated guard w/ health check) + drain mode on close.
- INCIDENT: my inline `chanam-ps -c` cleanup with `$_` got mangled and EMPTIED C:\Windows\System32\drivers\etc\hosts. Restored byte-exact from VSS shadow copy 4 (16:54 today): 2552 bytes, 24 FitGirl lines, hash match. Rule: hosts edits only via tested Rust code, never inline shell.
- Slint port launch-to-first-paint on Chanam (release, --dump): 180-215 ms over 4 runs, 192 ms with the centered build (Tauri/WebView2 was ~690 ms). Window: winit + software renderer, 520x700, opens centred at 700,190 on the 1920x1080 screen, edge-resizable (resize-border-width).
- Bosco test 2026-12-12: hover flickered on the download rows and the app vanished once while clicking rows. Causes found: (1) `view.rs` rebuilt each row's parts/acts models every 33 ms and Slint compares ModelRc by pointer, so the action buttons were re-created 30x/s; (2) the hover strip was a sibling of the row's TouchArea, so it stole hover from the row, vanished, reappeared at frame rate. Fixed: one stable model per job, strip nested inside the row's TouchArea. Crash left no trace because WER is disabled system-wide; added a panic hook appending to %LOCALAPPDATA%\DualDL\panic.log.
- STALE ENTRY left from the 19:2x experiment: `127.0.0.1 lancache.steamcontent.com # dualdl-steam-boost` was still in hosts; the app shows Fix, and Steam downloads point at a dead proxy until it is removed (Fix button, UAC).
- Second launch hands its args to the running window (named mutex + loopback door) and exits: process count stays 1, `--add` job appears in `state.json`.
