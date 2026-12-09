# Demo library

The README's pictures are made from this folder by `make screenshots`.

| File | What it is |
| --- | --- |
| `wishlist.json` | The albums: `[artist, album, genre]`, plus a MusicBrainz release-group id when the search picks the wrong one. |
| `fetch_metadata.py` | Run by hand after editing the wishlist: looks each album up on MusicBrainz and writes `library.json` (titles, years, track lengths, ids). Resumes where it stopped. |
| `library.json` | The facts, committed, so a build needs no lookups. |
| `fetch_similar.py` | Run by hand after `fetch_metadata.py`: asks ListenBrainz for artists similar to the demo's artists, as the server would, and writes `similar.json`. |
| `similar.json` | Those similar artists, committed: the demo's recommendations, loaded by `screenshots.py` so nothing is asked when the pictures are made. |
| `build_library.py` | Writes `out/music`: one silent FLAC per track with the real tags (artist MusicBrainz ids included) and length, plus `cover.jpg` from the Cover Art Archive (cached in `.cache/`). Plain Python. Also handy as music for `make dev`. |
| `plan.json` | The demo account: what was added lately, played (enough for a Wrapped year), liked, the playlists, the song on pause. |
| `screenshots.py` | Seeds a fresh server through its own API, takes the web shots (recommendations and Wrapped included), exports the phone's home to `out/phone`, pairs a throwaway phone and records the API answers the app's showcase replays (`out/phone/api.json`), and draws the hero. |
| `hero.html` | The laptop and phone the hero is drawn with. |

`out/` and `.cache/` are git-ignored. No audio is included, and cover art
is never committed except inside the screenshots; it belongs to its
artists and labels.
