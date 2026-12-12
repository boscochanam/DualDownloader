# DualDL board (live state)

Goal (Bosco 2026-12-12): D2 Fluent+ribbons UI, Steam boost (safe route = lancache-style local proxy), good CI/CD that tests it.

## Plan
1. [x] Experiment on Chanam: does Steam (steamcmd) accept 127.0.0.1 as lancache? Host header shape? Fallback when proxy down?
2. [ ] Restructure into workspace: crates/core (links, http engine, steam proxy, hosts) + src-tauri app (torrent, UI glue)
3. [ ] Steam proxy (allowlisted Steam hosts, local clients only, per-request link balancing, retry on other link)
4. [ ] Hosts toggle via elevated self-invoke (--hosts on/off), marker comment, idempotent
5. [ ] D2 UI + Steam boost card
6. [ ] Tests: engine (multi-loopback, ranges/no-ranges/flaky), steam proxy (fake CDN), hosts editor, UI smoke (Playwright)
7. [ ] CI: ubuntu core+ui, windows build+tests, windows steam-e2e (steamcmd anonymous via proxy + fallback), release on tag
8. [ ] Private GitHub repo, push, green CI
9. [ ] Install new exe on Chanam, real Steam check

## Findings
- ctrl.blog: Steam looks up lancache.steamcontent.com, sends plain HTTP with real CDN Host header; bypasses cache if unreachable/erroring.
- 2026-12-12 19:2x experiment (steamcmd app 1007, anonymous): 127.0.0.1 accepted as lancache. Requests: Host = real CDN (cacheN-sgp1.steamcontent.com, google2/alibaba/fastly.cdn.steampipe.steamcontent.com), path /depot/<id>/chunk|manifest/..., headers x-steam-proxy: LANCache, x-sls-https: enable, UA "Valve/Steam HTTP Client 1.0". 70 requests, Success.
- FALLBACK DOES NOT WORK: with proxy down + entry present, steamcmd retried 127.0.0.1 for minutes, never went direct; and it does not re-resolve after the entry is removed (needs restart). => entry must only exist while proxy is alive (elevated guard w/ health check) + drain mode on close.
- INCIDENT: my inline `chanam-ps -c` cleanup with `$_` got mangled and EMPTIED C:\Windows\System32\drivers\etc\hosts. Restored byte-exact from VSS shadow copy 4 (16:54 today): 2552 bytes, 24 FitGirl lines, hash match. Rule: hosts edits only via tested Rust code, never inline shell.
