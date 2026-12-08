"""Write demo/similar.json: similar artists for the demo's artists.

A maintainer tool, run by hand after fetch_metadata.py; similar.json is
committed so `make screenshots` shows recommendations without asking
anyone. For every artist MBID in library.json it asks ListenBrainz's labs
similar-artists data (open data, CC0), the same question and algorithm the
server asks (crates/server/src/recommend.rs), and keeps the first 50
answers like the server does. screenshots.py loads them into the database
in place of the server's own fetch.

    python3 demo/fetch_similar.py
"""

import json
import pathlib
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
API = "https://labs.api.listenbrainz.org/similar-artists/json"
ALGORITHM = "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30"
KEEP = 50
UA = "cdrack-demo-builder/0.1"


def similar(mbid):
    url = API + "?" + urllib.parse.urlencode({"artist_mbids": mbid, "algorithm": ALGORITHM})
    for attempt in range(6):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            with urllib.request.urlopen(req, timeout=30) as r:
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return []
            if e.code not in (429, 503) or attempt == 5:
                raise
            time.sleep(5 * (attempt + 1))
    return []


def main():
    lib = json.loads((HERE / "library.json").read_text(encoding="utf-8"))
    ids = sorted({i for a in lib["albums"] for i in a.get("artist_ids", [])})
    if not ids:
        raise SystemExit("library.json has no artist ids: run fetch_metadata.py first")
    out = {}
    for n, mbid in enumerate(ids):
        if n:
            time.sleep(1.1)
        # As the server keeps them: in ListenBrainz's order, not the artist
        # itself, names and comments trimmed.
        rows = [r for r in similar(mbid) if r["artist_mbid"] != mbid and (r.get("name") or "").strip()][:KEEP]
        out[mbid] = [[r["artist_mbid"].lower(), r["name"].strip(), (r.get("comment") or "").strip() or None,
                      int(r.get("score") or 0)] for r in rows]
        print(f"{mbid}: {len(out[mbid])}", flush=True)
    lines = ",\n".join(f" {json.dumps(k)}: [\n" + ",\n".join("  " + json.dumps(r, ensure_ascii=False) for r in v) + "\n ]"
                       if v else f" {json.dumps(k)}: []" for k, v in out.items())
    note = json.dumps("Similar artists from ListenBrainz's labs data (CC0), by MusicBrainz artist id: "
                      "[similar id, name, comment, score].")
    (HERE / "similar.json").write_text("{\n \"note\": " + note + ",\n \"similar\": {\n" + lines + "\n }\n}\n", encoding="utf-8")
    print(f"{len(out)} artists, {sum(len(v) for v in out.values())} similar")


if __name__ == "__main__":
    main()
