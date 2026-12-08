"""Turn demo/wishlist.json into demo/library.json with MusicBrainz facts.

A maintainer tool, run by hand when the wishlist changes; library.json is
committed so `make screenshots` needs no MusicBrainz lookups. Each wishlist
entry is [artist, album, genre] plus an optional release-group MBID when the
search would pick the wrong one. Only facts are kept: names, titles, years,
track lengths, the MBIDs that find each cover on the Cover Art Archive,
and the credited artists' MBIDs (the demo's recommendations start there).
Albums looked up before artist ids were kept get theirs on the next run.

    python3 demo/fetch_metadata.py
"""

import json
import pathlib
import sys
import time
import urllib.parse
import urllib.request

HERE = pathlib.Path(__file__).resolve().parent
API = "https://musicbrainz.org/ws/2/"
UA = "cdrack-demo-builder/0.1"
_last = 0.0


def get(path, **params):
    """One MusicBrainz call, at most one per 1.1 seconds (their limit is 1/s)."""
    global _last
    wait = 1.1 - (time.monotonic() - _last)
    if wait > 0:
        time.sleep(wait)
    params["fmt"] = "json"
    url = API + path + "?" + urllib.parse.urlencode(params)
    for attempt in range(8):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": UA})
            with urllib.request.urlopen(req, timeout=30) as r:
                _last = time.monotonic()
                return json.load(r)
        except urllib.error.HTTPError as e:
            if e.code != 503 or attempt == 7:
                raise
            time.sleep(5 * (attempt + 1))


def lucene(s):
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def find_group(artist, album):
    q = f"releasegroup:{lucene(album)} AND artist:{lucene(artist)}"
    groups = get("release-group", query=q, limit=10)["release-groups"]
    for g in groups:
        if g.get("primary-type") in ("Album", "EP") and g["title"].casefold() == album.casefold():
            return g["id"]
    if groups and groups[0]["score"] >= 90:
        return groups[0]["id"]
    sys.exit(f"no release group for {artist} - {album}: refine the title or give its MBID")


def pick_release(group):
    """The earliest official release; CD over digital over the rest."""
    rels = get("release", **{"release-group": group, "inc": "media", "limit": 100})["releases"]
    rels = [r for r in rels if r.get("status") in ("Official", None)] or rels

    def rank(r):
        fmts = {m.get("format") for m in r.get("media", [])}
        kind = 0 if "CD" in fmts else 1 if "Digital Media" in fmts else 2
        return (kind, r.get("date") or "9999", r["id"])

    return sorted(rels, key=rank)[0]["id"]


def main():
    wishlist = json.loads((HERE / "wishlist.json").read_text(encoding="utf-8"))
    # Entries already looked up are kept (and a run cut short resumes).
    path = HERE / "library.json"
    known = {}
    if path.exists():
        known = {tuple(a["wish"]): a for a in json.loads(path.read_text(encoding="utf-8"))["albums"]}
    albums = []
    for entry in wishlist:
        artist, album, genre = entry[:3]
        if (artist, album) in known:
            entry = {**known[(artist, album)], "genre": genre}
            if "artist_ids" not in entry:
                release = get(f"release/{entry['release']}", inc="artist-credits")
                entry["artist_ids"] = [c["artist"]["id"] for c in release["artist-credit"]]
                print(f"{entry['artist']}: {len(entry['artist_ids'])} artist id(s)", flush=True)
                save(path, albums + [entry] + [a for k, a in known.items() if list(k) not in [x["wish"] for x in albums + [entry]]])
            albums.append(entry)
            continue
        group = entry[3] if len(entry) > 3 else find_group(artist, album)
        release = get(f"release/{pick_release(group)}", inc="recordings+artist-credits+release-groups")
        rg = release["release-group"]
        credit = "".join(c["name"] + c.get("joinphrase", "") for c in release["artist-credit"])
        discs = []
        for medium in release["media"]:
            if any(v in (medium.get("format") or "") for v in ("DVD", "Blu-ray", "VHS")):
                continue  # a bonus video disc: no audio tracks to rip
            tracks = [
                [t["title"], int(t.get("length") or t["recording"].get("length") or 180_000)]
                for t in medium.get("tracks", [])
            ]
            if tracks:
                discs.append({"title": medium.get("title") or None, "tracks": tracks})
        year = (rg.get("first-release-date") or release.get("date") or "")[:4]
        albums.append({
            "wish": [artist, album],
            "artist": credit,
            "title": rg["title"],
            "year": int(year) if year else None,
            "genre": genre,
            "release_group": rg["id"],
            "release": release["id"],
            "artist_ids": [c["artist"]["id"] for c in release["artist-credit"]],
            "discs": discs,
        })
        print(f"{credit} - {rg['title']} ({year}): {sum(len(d['tracks']) for d in discs)} tracks", flush=True)
        save(path, albums + [a for k, a in known.items() if a not in albums and list(k) not in [x["wish"] for x in albums]])
    save(path, albums)


def save(path, albums):
    out = {
        "note": "Facts from MusicBrainz (CC0). Covers are fetched from the Cover Art Archive "
                "when the demo is built and are never committed; they belong to their owners.",
        "albums": albums,
    }
    path.write_text(json.dumps(out, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
