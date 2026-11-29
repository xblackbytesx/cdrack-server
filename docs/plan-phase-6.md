# Phase 6 plan: knowing who the artists are, then recommendations

Goal: CDRack knows which MusicBrainz artist each of the library's artists
is, checked by the owner, kept in CDRack first and written into the files
when the owner chooses. On top of that, home shows recommendations: more
from what we already have, and (for whoever wants it) artists we do not
have yet, clearly labeled as such.

The contract is `AGENTS.md` (decisions 4, 6 to 9, 37 to 41 and 89 cover
the ground this phase builds on); this plan does not override it. The
app's side lives in its own repo, `cdrack`, with its own `AGENTS.md`.

## Why this order

Recommendations from open data (ListenBrainz) work on MusicBrainz artist
ids, and only about 12% of the library's files carry MusicBrainz ids (the
owner's report). Matching artists is useful on its own (correct ids in
the files help every other tool) and has to be right before anything is
built on it, so it comes first, as its own feature.

## In scope

- Step 0: the greeting on home becomes optional (a per-person setting,
  web and phone). Independent of the rest; done first.
- Step 1: artist matching. Every artist and album artist name in a
  library is looked up at MusicBrainz, matched where it is certain,
  queued for the owner where it is not, and the confirmed ids become
  ordinary edits (a changeset the owner applies), then optionally
  written to files.
- Step 2: differences with MusicBrainz, for matched artists only: name
  spelling and sort name. Shown as suggestions the owner stages through
  the editor; never applied by themselves.
- Step 3: spike S6, recommendation sources compared on the real artist
  list: ListenBrainz similar artists against Deezer related artists
  (coverage, quality by ear, stability, terms).
- Step 4: recommendations on home, web and phone.
- Step 5: version, deploy guide, README.

## Out of scope

A general tag fixer that retags albums from MusicBrainz releases (a
Picard of our own: large, and risky on a hand-tagged library). Recording
and release ids (maybe later, the same pattern). Playing anything we do
not have. Any service that needs an account or an API key from the
household. Last.fm for recommendations.

## Decisions settled in step 0

The owner answered decisions 2 to 5 on 2026-11-29 (each as proposed,
with decision 2's ID3 joining made Picard's).

1. **The greeting is a per-person setting**, on by default, in Settings
   on the web; the phone follows it (`/api/v1/me`), like the ReplayGain
   setting (decision 58).
2. **MusicBrainz ids become editable fields**: `artist_ids` and
   `album_artist_ids` (lists, in the order of the names) join the
   overlay (decision 37), so a confirmed match is an edit like any
   other: staged, reviewed, applied, revertible, and written to files by
   "Write to files" (Vorbis `MUSICBRAINZ_ARTISTID` and
   `MUSICBRAINZ_ALBUMARTISTID` once per id; ID3v2 `TXXX:MusicBrainz
   Artist Id` and `TXXX:MusicBrainz Album Artist Id`, several ids as
   Picard writes them: NUL-separated in ID3v2.4, `/`-joined in ID3v2.3).
   The write check that MusicBrainz ids
   stay unchanged (decision 41) then applies to every id field except
   the ones being written.
3. **Certain means**: the name matches one MusicBrainz artist exactly
   (case and accents aside) and at least one of our albums by that
   artist matches one of its release groups by title; or the files
   already carry the id. Everything else (several artists of that name,
   no album in common, no hit) goes to the owner's queue with the
   candidates (name, disambiguation, country, years, a few release
   groups) and "None of these".
4. **Matches live in CDRack first**: a table of name to id per library,
   with how it was decided (`files`, `certain`, `owner`). Confirming
   stages the ids on every track of that artist into the owner's draft;
   the owner applies it like any edit. Nothing reaches the files until
   "Write to files".
5. **MusicBrainz is asked politely**: one request a second, a
   `CDRack/<version>` user agent with the source address (their rule),
   answers cached; only artist names and album titles (for the check in
   decision 3) leave the server. Behind an operator
   switch, off by default, like LRCLIB (`CDRACK_MUSICBRAINZ`).
6. **Recommendations stay inside the library by default**: "Because you
   play X" picks artists and albums we own. "Not in your library" is a
   separate row, a per-person opt-in, labeled on every card, linking out
   to the artist's MusicBrainz page, never playable.
7. **One source behind one interface**, picked by spike S6; the other
   may come later. Data is fetched per artist and refreshed slowly; home
   never waits on an outside service.

## Steps

### Step 0: optional greeting

Built 2026-11-29 (decision 91).

`users.show_greeting` (default on), a switch in Settings, home without
the greeting card when off; `api::Me.show_greeting` and the app's home
following it. Tests: the setting round trip, home with and without, the
phone's flag.

### Step 1: artist matching

Built 2026-11-29 (decisions 92 to 95).

- `artist_matches` (library, name, mbid or none, how, decided by, when)
  and `mb_cache` (query, answer, fetched).
- A job (like the lyrics job) walks the library's artist names, asks
  MusicBrainz (`/ws/2/artist?query=`, then the candidate's release
  groups), and records certain matches or queues the rest.
- Manage gets an **Artists** tab: counts (matched from files, matched
  for certain, to review, none), the review queue one artist at a time
  with the candidates side by side and our albums by that name, and
  "Stage ids for N artists" for the confirmed ones.
- Overlay fields and `tagwrite` keys for the two id lists; the editor
  shows them read-only with "Back to the file's value".
- Tests on a stand-in MusicBrainz: certain and uncertain names, two
  artists with one name, a confirmed id staged, applied, written to a
  FLAC and an MP3 and undone byte for byte.

### Step 2: differences with MusicBrainz

Built 2026-11-29 (decision 96; any difference is shown, case and accents
included).

For matched artists: our name against MusicBrainz's name and sort name
(only where they differ beyond case and accents), listed on the Artists
tab, each with "Use MusicBrainz's" (stages the change) or "Keep ours"
(remembered).

### Step 3: spike S6

Skipped (the owner, 2026-11-29): ListenBrainz was chosen without it
(decision 97), checked once by hand against a public artist id.

On the owner's real artist list, after step 1: how many artists each
source knows, how many suggestions land inside the library, a blind
listen to twenty suggestions each, and what the terms allow. The answer
goes into `AGENTS.md`, then step 4 is planned in detail.

### Step 4: recommendations

Built 2026-11-29 (decision 97, app A32).

Shelves on home (web and phone): "Because you play X" (inside the
library, ranked by the person's own listens), and "Not in your library"
for those who turned it on. Details after S6.

### Step 5: release

Prepared 2026-11-29: server 0.9.0 (Cargo, lockfile, the deploy guide's
upgrade note, README), app 0.4.0 against `cdrackCoreRef=v0.9.0`, the
privacybox switches staged. Tags are the owner's: the server first.

## Exit criteria (the owner's)

The Artists tab's queue reviewed on the real library; a few artists'
ids written to files and checked in another tagger; a week with
recommendations on home.
