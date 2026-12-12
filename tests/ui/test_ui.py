"""UI tests for ui/index.html with a fake Tauri bridge. Run: python3 tests/ui/test_ui.py [outdir]"""
import json, pathlib, sys
from playwright.sync_api import sync_playwright

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else ROOT / "target" / "ui-shots")
OUT.mkdir(parents=True, exist_ok=True)
MB = 1048576

LAN = {"ip": "192.168.1.100", "label": "LAN", "name": "Ethernet", "phone": False, "enabled": True, "rate": 64.6 * MB}
PHONE = {"ip": "192.168.42.129", "label": "Phone", "name": "Ethernet 3", "phone": True, "enabled": True, "rate": 45.8 * MB}
STEAM_OFF = {"on": False, "entry": False, "stale": False, "busy": False, "requests": 0, "bytes": 0, "error": None}
JOBS = [
    {"id": "h3", "kind": "http", "name": "ubuntu-26.04-desktop-amd64.iso", "total": 4_200_000_000, "done": 2_268_000_000, "speed": 105 * MB, "status": "active", "error": None,
     "shares": [{"ip": LAN["ip"], "bytes": 1_300_000_000}, {"ip": PHONE["ip"], "bytes": 968_000_000}], "secs": 20},
    {"id": "t1", "kind": "torrent", "name": "Big Buck Bunny (1080p)", "total": 270_000_000, "done": 110_000_000, "speed": 4.2 * MB, "status": "active", "error": None, "shares": [], "secs": 30},
    {"id": "h2", "kind": "http", "name": "Blender-5.1-windows-x64.msi", "total": 390_000_000, "done": 390_000_000, "speed": 0, "status": "done", "error": None, "shares": [], "secs": 4},
    {"id": "h1", "kind": "http", "name": "dataset-shard-0007.tar", "total": 1_200_000_000, "done": 510_000_000, "speed": 0, "status": "paused", "error": None, "shares": [], "secs": 12},
]

def state(links=(LAN, PHONE), jobs=JOBS, steam=STEAM_OFF):
    return {"links": list(links), "jobs": list(jobs), "dir": "C:\\Users\\x\\Downloads\\DualDL", "notice": None, "steam": steam}

failures = []
def check(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond: failures.append(msg)

with sync_playwright() as p:
    b = p.chromium.launch()
    pg = b.new_page(viewport={"width": 520, "height": 760}, device_scale_factor=2)
    errors = []
    pg.on("pageerror", lambda e: errors.append(str(e)))
    pg.add_init_script(path=str(pathlib.Path(__file__).with_name("stub.js")))
    pg.goto((ROOT / "ui" / "index.html").as_uri())
    emit = lambda s: pg.evaluate("s => window.__emit(s)", s)
    calls = lambda: pg.evaluate("window.__calls")

    # 1. empty / no links
    emit(state(links=(), jobs=()))
    pg.wait_for_timeout(200)
    check("Looking for connections" in pg.inner_text("#links"), "no-links state explains how to add 5G")
    check("Paste a link" in pg.inner_text("#list"), "empty download list has a hint")
    pg.screenshot(path=str(OUT / "01-empty.png"))

    # 2. two links downloading: ribbons, number, bars
    for _ in range(25):
        emit(state()); pg.wait_for_timeout(100)
    check(pg.locator("#rib path[stroke-dasharray]").count() == 2, "two live ribbons with flow highlights")
    inside = pg.evaluate("""() => { const r = document.getElementById('rib').getBoundingClientRect();
        return [...document.querySelectorAll('#rib text')].every(t => { const b = t.getBoundingClientRect();
          return b.top >= r.top - 0.5 && b.bottom <= r.bottom + 0.5 && b.left >= r.left - 0.5 && b.right <= r.right + 0.5; }); }""")
    check(inside, "ribbon labels sit fully inside the ribbon graphic")
    big = float(pg.inner_text("#big"))
    check(100 <= big <= 112, f"headline number eases to combined speed (got {big})")
    check(pg.locator("#links .sc").count() == 2, "one connection card per link")
    check("Phone (USB tethering)" in pg.inner_text("#links"), "phone link named plainly")
    check(pg.locator(".item").count() == 4, "four download cards")
    check(pg.locator(".item.done .ok").count() == 1, "finished item shows a check")
    check(pg.locator(".item").first.locator(".pb i").count() == 2, "multi-link download bar is split by link")
    check("Downloading 2 files" in pg.inner_text("#sub"), "status line counts active downloads")
    pg.screenshot(path=str(OUT / "02-downloading.png"))

    # 3. paste anywhere adds
    pg.evaluate("""() => { const e = new Event('paste', {bubbles: true}); e.clipboardData = {getData: () => 'https://example.com/a.iso'}; document.body.dispatchEvent(e); }""")
    pg.wait_for_timeout(100)
    check(["add", {"text": "https://example.com/a.iso"}] in calls(), "Ctrl+V anywhere calls add()")

    # 4. link toggle
    pg.locator('#links [data-ip="192.168.42.129"] .tg').click()
    check(["set_link", {"ip": "192.168.42.129", "on": False}] in calls(), "link switch turns that link off")

    # 5. Steam boost: on -> busy confirm -> force
    pg.click("#stg")
    pg.wait_for_timeout(50)
    check(["steam_set", {"on": True, "force": False}] in calls(), "Steam boost switch asks the backend to enable")
    on = dict(STEAM_OFF, on=True, entry=True, busy=True, requests=812, bytes=640 * MB)
    emit(state(steam=on)); pg.wait_for_timeout(100)
    check(pg.locator("#stg.on").count() == 1, "boost switch shows on")
    check("640 MB boosted" in pg.inner_text("#stx"), "boost card shows bytes boosted")
    check("Steam boosted" in pg.inner_text("#sub"), "status line mentions Steam boost while busy")
    pg.screenshot(path=str(OUT / "03-steam-on.png"))
    pg.evaluate("window.__respond.steam_set = {reject: 'busy'}")
    pg.click("#stg"); pg.wait_for_timeout(150)
    check(pg.locator("#dlg.on").count() == 1, "turning off during a Steam download asks first")
    pg.screenshot(path=str(OUT / "04-steam-confirm.png"))
    pg.evaluate("window.__respond.steam_set = null")
    pg.click("#dforce"); pg.wait_for_timeout(100)
    check(["steam_set", {"on": False, "force": True}] in calls(), "'Turn off anyway' forces it")

    # 6. stale entry -> Fix
    emit(state(steam=dict(STEAM_OFF, entry=True, stale=True))); pg.wait_for_timeout(100)
    check(pg.is_visible("#sfix"), "leftover hosts entry shows a Fix button")
    pg.click("#sfix"); pg.wait_for_timeout(50)
    check(["steam_fix", {}] in calls(), "Fix calls steam_fix")
    pg.screenshot(path=str(OUT / "05-steam-stale.png"))

    # 7. declined UAC surfaces the error text
    pg.evaluate("window.__respond.steam_set = {reject: 'Admin approval was declined, so Steam boost stays off.'}")
    emit(state()); pg.click("#stg"); pg.wait_for_timeout(150)
    check("declined" in pg.inner_text("#bar"), "declined admin prompt is explained")

    check(not errors, f"no JavaScript errors ({errors})")
    b.close()

(OUT / "result.json").write_text(json.dumps({"failures": failures}))
print(f"\n{len(failures)} failure(s); screenshots in {OUT}")
sys.exit(1 if failures else 0)
