"""Seed a CDRack server with the demo library and take the README's pictures.

Steps, each a subcommand (`all` runs seed, shoot and export):

  seed    sign in as the demo account, add the library, scan it, then make it
          look lived in from demo/plan.json: albums added over the past weeks,
          listens, likes and playlists, all through the server's own API
  shoot   the web screenshots -> docs/screenshots/ (home, an album, now
          playing, stats, search, recommendations and Wrapped)
  export  what the phone's home shows (the same albums, covers and playlists)
          -> demo/out/phone/, for the app's showcase test (cdrack repo)
  hero    the laptop + phone picture -> docs/screenshots/hero.png, from the
          web home and the app's phone-home.png

Run by `make screenshots` (docker/docker-compose-screenshots.yml), which sets:
  CDRACK_URL       the server, e.g. http://cdrack:8080
  DATABASE_URL     its Postgres (read for ids; seed fixes the added dates)
  CDRACK_ACCOUNT   file holding `cdrack-server user add` output (the passphrase)
  CDRACK_MUSIC     the music folder as the server sees it (default /music)
Needs playwright and pg8000.
"""

import datetime as dt
import json
import os
import pathlib
import random
import re
import sys
import time
import urllib.parse
import uuid
import zoneinfo

import pg8000.native
from playwright.sync_api import sync_playwright

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
SHOTS = REPO / "docs" / "screenshots"
PHONE = HERE / "out" / "phone"
URL = os.environ.get("CDRACK_URL", "http://localhost:8080").rstrip("/")
PLAN = json.loads((HERE / "plan.json").read_text(encoding="utf-8"))
WIDTH, HEIGHT = 1440, 900
ZONE = zoneinfo.ZoneInfo("Europe/Amsterdam")  # the server's CDRACK_TIMEZONE


def wrapped_year():
    """The latest Wrapped that is open: a year opens on December 1."""
    today = dt.datetime.now(ZONE).date()
    return today.year if today.month == 12 else today.year - 1


def db():
    u = urllib.parse.urlparse(os.environ["DATABASE_URL"])
    return pg8000.native.Connection(
        user=urllib.parse.unquote(u.username or "postgres"),
        password=urllib.parse.unquote(u.password) if u.password else None,
        host=u.hostname or "localhost",
        port=u.port or 5432,
        database=(u.path or "/postgres").lstrip("/") or "postgres",
    )


def passphrase():
    text = pathlib.Path(os.environ["CDRACK_ACCOUNT"]).read_text(encoding="utf-8")
    m = re.search(r"\(shown once\): (\S+)", text)
    if not m:
        sys.exit(f"no passphrase in {os.environ['CDRACK_ACCOUNT']}: {text!r}")
    return m.group(1)


def wait_for_server():
    import urllib.request

    for _ in range(240):
        try:
            with urllib.request.urlopen(URL + "/login", timeout=5) as r:
                if r.status == 200:
                    return
        except OSError:
            pass
        time.sleep(1)
    sys.exit(f"{URL} did not come up")


class Api:
    """The server's own endpoints, signed in, as its pages call them."""

    def __init__(self, ctx):
        self.req = ctx.request
        self.headers = {"Origin": URL}

    def form(self, path, data):
        r = self.req.post(URL + path, form=data, headers=self.headers, max_redirects=0)
        if r.status >= 400:
            sys.exit(f"POST {path}: {r.status} {r.text()[:300]}")
        return r

    def json(self, path, body):
        r = self.req.post(URL + path, data=json.dumps(body), headers={**self.headers, "Content-Type": "application/json"})
        if r.status >= 400:
            sys.exit(f"POST {path}: {r.status} {r.text()[:300]}")
        return r.json() if r.text() else None


def sign_in(ctx):
    page = ctx.new_page()
    page.goto(URL + "/login")
    page.fill('input[name="name"]', PLAN["account"])
    page.fill('input[name="passphrase"]', passphrase())
    page.click('button[type="submit"]')
    page.wait_for_url(lambda u: "/login" not in u)
    page.close()


def album_ids(conn):
    rows = conn.run("SELECT id, artist_name, title FROM albums")
    return {(a, t): i for i, a, t in rows}


def find(ids, artist, title):
    for (a, t), i in ids.items():
        if a and t and a.casefold().startswith(artist.casefold()) and t.casefold() == title.casefold():
            return i
    sys.exit(f"album not in the library: {artist} - {title}")


def seed(ctx):
    conn = db()
    api = Api(ctx)
    conn.run("UPDATE users SET display_name = :d WHERE name = :n", d=PLAN["display_name"], n=PLAN["account"])
    if conn.run("SELECT 1 FROM listens"):
        sys.exit("this database is seeded already: start from an empty one")
    if not conn.run("SELECT 1 FROM libraries WHERE name = :n", n=PLAN["library"]):
        api.form("/admin", {"name": PLAN["library"], "folders": os.environ.get("CDRACK_MUSIC", "/music")})
    lib = conn.run("SELECT id FROM libraries WHERE name = :n", n=PLAN["library"])[0][0]
    me = conn.run("SELECT id FROM users WHERE name = :n", n=PLAN["account"])[0][0]
    api.form(f"/admin/libraries/{lib}/owner", {"owner": str(me)})
    if not conn.run("SELECT 1 FROM scans WHERE library_id = :l", l=lib):
        api.form(f"/admin/libraries/{lib}/scan", {})
    for _ in range(600):
        state = conn.run("SELECT state FROM scans WHERE library_id = :l ORDER BY id DESC LIMIT 1", l=lib)
        if state and state[0][0] != "running":
            break
        time.sleep(1)
    if not state or state[0][0] != "done":
        sys.exit(f"scan ended {state}")
    ids = album_ids(conn)
    print(f"scanned: {len(ids)} albums")

    # A library that grew over weeks: plan order is newest first, the rest
    # earlier still. Only the demo's dates are touched.
    now = dt.datetime.now(dt.timezone.utc)
    newest = [find(ids, a, t) for a, t in PLAN["recently_added"]]
    rest = sorted(set(ids.values()) - set(newest))
    for n, album in enumerate(newest + rest):
        conn.run("UPDATE albums SET added_at = :t WHERE id = :i", t=now - dt.timedelta(hours=20 + 31 * n), i=album)

    # Listens: the albums of "Jump back in", most recent first, plus weeks
    # of history for the stats.
    rng = random.Random(7)
    tracks = {}
    for i, album, ms in conn.run("SELECT id, album_id, duration_ms FROM tracks ORDER BY album_id, disc_number, track_number"):
        tracks.setdefault(album, []).append((i, ms))
    listens = []
    t = now - dt.timedelta(minutes=40)
    for artist, title in PLAN["jump_back_in"]:
        for track, ms in tracks[find(ids, artist, title)][:4]:
            listens.append((track, t, ms))
            t -= dt.timedelta(milliseconds=ms + 2_000)
        t -= dt.timedelta(hours=rng.randint(3, 20))
    everything = list(ids.values())
    favorites = [find(ids, a, b) for a, b in PLAN["jump_back_in"]]
    # Enough history for the stats and for a whole Wrapped year.
    days = max(90, (dt.datetime.now(ZONE).date() - dt.date(wrapped_year(), 1, 1)).days + 1)
    for day in range(1, days):
        start = now - dt.timedelta(days=day, hours=rng.choice([8, 12, 17, 19, 21, 22]))
        for _ in range(rng.randint(0, 3)):
            album = rng.choice(favorites if rng.random() < 0.6 else everything)
            for track, ms in tracks[album]:
                if rng.random() < 0.85:
                    listens.append((track, start, ms))
                start += dt.timedelta(milliseconds=ms)
    for i in range(0, len(listens), 400):
        batch = [
            {"id": str(uuid.UUID(int=rng.getrandbits(128), version=4)), "track": tr,
             "started_at": int(at.timestamp() * 1000), "played_ms": ms}
            for tr, at, ms in listens[i:i + 400]
        ]
        api.json("/api/listens", {"listens": batch})
    print(f"listens: {len(listens)}")

    for artist, title in PLAN["liked_albums"]:
        api.json("/api/likes", {"album": find(ids, artist, title), "liked": True})
    for artist, title in PLAN["liked_from"]:
        for track, _ in tracks[find(ids, artist, title)][::2]:
            api.json("/api/likes", {"track": track, "liked": True})
    for p in PLAN["playlists"]:
        picks = []
        for artist, title, n in p["from"]:
            picks += [tr for tr, _ in tracks[find(ids, artist, title)][:n]]
        api.json("/api/playlists", {"name": p["name"], "tracks": picks})

    # Recommendations from demo/similar.json (ListenBrainz's data, fetched
    # by hand) instead of the server's own fetch, which stays off: nothing
    # leaves the machine. The lists go in first, then the overview page
    # matches the artists by the ids the files carry.
    similar = json.loads((HERE / "similar.json").read_text(encoding="utf-8"))["similar"]
    for mbid, rows in similar.items():
        for other, name, comment, score in rows:
            conn.run("INSERT INTO similar_artists (mbid, similar_mbid, name, comment, score) "
                     "VALUES (:m, :o, :n, :c, :s) ON CONFLICT DO NOTHING",
                     m=mbid, o=other, n=name, c=comment, s=score)
        conn.run("INSERT INTO similar_fetched (mbid) VALUES (:m) ON CONFLICT DO NOTHING", m=mbid)
    r = ctx.request.get(f"{URL}/libraries/{lib}")
    if not r.ok:
        sys.exit(f"GET /libraries/{lib}: {r.status}")
    matched = conn.run("SELECT count(*) FROM artist_matches WHERE library_id = :l AND state = 'files'", l=lib)[0][0]
    api.form("/settings/recommendations", {"outside": "on"})
    print(f"recommendations: {matched} artists matched by their files")
    conn.close()


def settle(page):
    page.wait_for_load_state("networkidle")
    # The pages use the system's UI font; headless Linux would fall back to
    # DejaVu. Roboto is in the same stack and is what most phones show.
    page.add_style_tag(content=':root { --font-sans: Roboto, "Noto Sans", sans-serif; }')
    page.evaluate("document.fonts.ready")
    page.evaluate(
        """Promise.all([...document.images].filter(i => !i.hidden && i.src)
             .map(i => i.complete ? 0 : new Promise(r => { i.onload = i.onerror = r; })))"""
    )
    page.wait_for_timeout(600)


def start_playing(page, artist, title, conn, track=2):
    """Start an album and pause on its second track, so the bar shows a song."""
    album = find(album_ids(conn), artist, title)
    page.goto(f"{URL}/albums/{album}")
    settle(page)
    page.locator(".track-play").nth(track - 1).click()
    page.wait_for_function("document.querySelector('#player').dataset.state === 'playing'", timeout=20_000)
    page.wait_for_timeout(1500)
    page.click('#player [data-action="toggle"]')
    page.wait_for_function("document.querySelector('#player').dataset.state !== 'playing'")
    # A third of the way in, as if paused mid-song.
    page.evaluate("""() => { const s = document.querySelector('#player .player-seek'); s.value = 340;
                             s.dispatchEvent(new Event('input', {bubbles: true}));
                             s.dispatchEvent(new Event('change', {bubbles: true})); }""")
    page.wait_for_timeout(800)


def go(page, path):
    """Client-side navigation, as a click on a link does: the player keeps playing."""
    page.evaluate("""u => { const a = document.createElement('a'); a.href = u; a.setAttribute('hx-boost', 'true');
                         document.querySelector('#main').append(a); htmx.process(a); a.click(); }""", path)
    page.wait_for_url(URL + path)


def shoot(ctx_for):
    SHOTS.mkdir(parents=True, exist_ok=True)
    conn = db()
    p = PLAN["playing"]
    for scheme in ("dark", "light"):
        ctx = ctx_for(scheme)
        page = ctx.new_page()
        start_playing(page, p["artist"], p["album"], conn, p.get("track", 2))
        go(page, "/")
        settle(page)
        page.screenshot(path=SHOTS / f"home-{scheme}.png")
        a = PLAN["album_shot"]
        # Client-side navigation keeps the player; a full load would reset it.
        go(page, f"/albums/{find(album_ids(conn), a[0], a[1])}")
        settle(page)
        page.screenshot(path=SHOTS / f"album-{scheme}.png")
        if scheme == "dark":
            page.click('#player [data-action="expand"]')
            settle(page)
            page.screenshot(path=SHOTS / "now-playing-dark.png")
            page.click('#now-playing [data-action="collapse"]')
            go(page, "/stats")
            settle(page)
            page.screenshot(path=SHOTS / "stats-dark.png")
            go(page, "/search")
            settle(page)
            page.fill('input[name="q"]', PLAN["search"])
            page.wait_for_timeout(1200)
            settle(page)
            page.screenshot(path=SHOTS / "search-dark.png")
            go(page, "/")
            settle(page)
            page.evaluate("document.getElementById('because-1').closest('section').scrollIntoView({block: 'start'})")
            settle(page)
            page.screenshot(path=SHOTS / "recommendations-dark.png")
            # Last: a full load starts the story (and leaves the player behind).
            page.goto(f"{URL}/wrapped/{wrapped_year()}")
            settle(page)
            page.wait_for_timeout(2500)  # the minutes count up
            page.screenshot(path=SHOTS / "wrapped-dark.png")
        ctx.close()
    conn.close()


def playing_track(conn):
    """The song the web shots pause on, for the phone's player bar."""
    p = PLAN["playing"]
    album = find(album_ids(conn), p["artist"], p["album"])
    t = conn.run(
        "SELECT t.id, t.title, t.artist, a.title, c.hash, c.accent, t.duration_ms FROM tracks t "
        "JOIN albums a ON a.id = t.album_id LEFT JOIN covers c ON c.id = a.cover_id "
        "WHERE t.album_id = :a ORDER BY t.disc_number, t.track_number OFFSET :n LIMIT 1",
        a=album, n=p.get("track", 2) - 1)[0]
    return dict(zip(["id", "title", "artist", "album", "cover", "accent", "duration_ms"], t))


def export():
    """What the app's home shows, from the same database, for its showcase test."""
    conn = db()
    PHONE.mkdir(parents=True, exist_ok=True)
    (PHONE / "covers").mkdir(exist_ok=True)
    user = conn.run("SELECT id FROM users WHERE name = :n", n=PLAN["account"])[0][0]
    card = ("SELECT a.id, a.library_id, a.title, a.artist_name, a.year, c.hash, c.accent, "
            "(SELECT count(*) FROM tracks t WHERE t.album_id = a.id), "
            "(SELECT coalesce(sum(t.duration_ms), 0)::bigint FROM tracks t WHERE t.album_id = a.id) "
            "FROM albums a LEFT JOIN covers c ON c.id = a.cover_id ")
    keys = ["id", "library", "title", "artist", "year", "cover", "accent", "tracks", "duration_ms"]
    recent = conn.run(card + "ORDER BY a.added_at DESC, a.id DESC LIMIT 12")
    played = conn.run(
        card + "JOIN (SELECT album_id, max(started_at) AS last FROM listens WHERE user_id = :u AND album_id IS NOT NULL "
        "GROUP BY album_id) l ON l.album_id = a.id ORDER BY l.last DESC LIMIT 12", u=user)
    playlists = conn.run(
        "SELECT p.id, p.name, (SELECT count(*) FROM playlist_tracks e WHERE e.playlist_id = p.id) "
        "FROM playlists p WHERE p.owner_id = :u ORDER BY p.id", u=user)
    counts = conn.run("SELECT (SELECT count(*) FROM albums), (SELECT count(*) FROM tracks)")[0]
    data = {
        "name": PLAN["display_name"],
        "account": PLAN["account"],
        "albums": counts[0],
        "tracks": counts[1],
        "recent": [dict(zip(keys, r)) for r in recent],
        "jump_back": [dict(zip(keys, r)) for r in played],
        "playlists": [{"id": i, "name": n, "tracks": c} for i, n, c in playlists],
        "playing": playing_track(conn),
    }
    (PHONE / "home.json").write_text(json.dumps(data, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")
    # Every album's cover: the phone's other screens show more than home.
    hashes = {h for (h,) in conn.run("SELECT DISTINCT c.hash FROM albums a JOIN covers c ON c.id = a.cover_id")}
    with sync_playwright() as pw:
        browser = pw.chromium.launch(args=["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"])
        ctx = browser.new_context()
        sign_in(ctx)
        for h in hashes:
            r = ctx.request.get(f"{URL}/art/{h}/512")
            if r.ok:
                (PHONE / "covers" / f"{h}.jpg").write_bytes(r.body())
        calls = record_api(ctx, conn, data["playing"]["id"])
        browser.close()
    print(f"exported {len(data['recent'])} recent, {len(data['jump_back'])} played, {len(hashes)} covers, "
          f"{calls} API answers to {PHONE}")
    conn.close()


def record_api(ctx, conn, playing):
    """What the phone's client asks the server, answered by the demo server,
    for the app's showcase (album, now playing, recommendations, Wrapped).
    A throwaway phone is paired and approved like a real one; the app's
    test serves these answers back to the real client. -> out/phone/api.json"""
    def post(path, body):
        r = ctx.request.post(URL + path, data=json.dumps(body), headers={"Content-Type": "application/json"})
        if not r.ok:
            sys.exit(f"POST {path}: {r.status} {r.text()[:300]}")
        return r.json()

    started = post("/api/v1/pairings", {"device_name": "Demo phone"})
    Api(ctx).form("/settings/devices/answer", {"code": started["code"], "name": "Demo phone", "answer": "approve"})
    answer = post("/api/v1/pairings/poll", {"poll": started["poll"]})
    if not answer.get("token"):
        sys.exit(f"pairing the demo phone: {answer}")
    auth = {"Authorization": f"Bearer {answer['token']}"}
    calls = []

    def get(path, query=None):
        q = urllib.parse.urlencode(query or {})
        r = ctx.request.get(f"{URL}/api/v1{path}" + (f"?{q}" if q else ""), headers=auth)
        if not r.ok:
            sys.exit(f"GET /api/v1{path}: {r.status} {r.text()[:300]}")
        calls.append({"path": f"/api/v1{path}", "query": query or {}, "body": r.text()})
        return r.json()

    # The client's sync: pages until no more, the likes, each playlist.
    cursor = ""
    while True:
        page = get("/sync", {"cursor": cursor})
        cursor = page["cursor"]
        if not page["more"]:
            break
    get("/likes")
    for p in page["playlists"]:
        get(f"/playlists/{p['id']}")
    get("/recent")
    get("/recommendations")
    year = wrapped_year()
    get(f"/wrapped/{year}")
    a = PLAN["album_shot"]
    shots = {"album": find(album_ids(conn), a[0], a[1]), "playing": playing, "year": year}
    out = {"shots": shots, "calls": calls}
    (PHONE / "api.json").write_text(json.dumps(out, ensure_ascii=False) + "\n", encoding="utf-8")
    return len(calls)


def hero():
    phone = PHONE / "phone-home.png"
    if not phone.exists():
        phone = SHOTS / "phone-home.png"
    if not phone.exists():
        sys.exit("no phone-home.png: run the app's `make showcase` first (it writes demo/out/phone/phone-home.png)")
    params = {"laptop": (SHOTS / "home-dark.png").as_uri(), "phone": phone.as_uri()}
    home = PHONE / "home.json"
    if home.exists():
        # The card's glow: the accent that washes the web home (its newest album's).
        accent = next((a["accent"] for a in json.loads(home.read_text(encoding="utf-8"))["recent"] if a["accent"]), None)
        if accent:
            params["accent"] = accent
    page_url = (HERE / "hero.html").as_uri() + "?" + urllib.parse.urlencode(params)
    with sync_playwright() as pw:
        browser = pw.chromium.launch(args=["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage", "--allow-file-access-from-files"])
        page = browser.new_page(viewport={"width": 1600, "height": 1000}, device_scale_factor=1.5)
        page.goto(page_url)
        page.evaluate("document.fonts.ready")
        page.wait_for_function("document.body.dataset.ready === 'yes'")
        page.locator("#stage").screenshot(path=SHOTS / "hero.png", omit_background=True)
        browser.close()
    print(f"wrote {SHOTS / 'hero.png'}")


def main():
    what = sys.argv[1] if len(sys.argv) > 1 else "all"
    if what == "hero":
        return hero()
    if what == "export":
        return export()
    wait_for_server()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(args=["--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
                                           "--autoplay-policy=no-user-gesture-required"])

        def ctx_for(scheme):
            ctx = browser.new_context(viewport={"width": WIDTH, "height": HEIGHT}, device_scale_factor=2,
                                      color_scheme=scheme, timezone_id="Europe/Amsterdam", locale="en-US",
                                      # Playwright's waits evaluate strings, which the strict CSP refuses.
                                      bypass_csp=True)
            sign_in(ctx)
            return ctx

        if what in ("seed", "all"):
            ctx = ctx_for("dark")
            seed(ctx)
            ctx.close()
        if what in ("shoot", "all"):
            shoot(ctx_for)
        browser.close()
    if what == "all":
        export()


if __name__ == "__main__":
    main()
