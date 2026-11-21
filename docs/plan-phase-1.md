# Phase 1 plan: a library you can browse and play

Goal: CDRack scans the household library (about 875 albums, mostly FLAC,
some MP3 320, many multi-disc), and every user can log in, browse, search
and play it in the browser with a player that feels like Spotify. Nothing
in the library is ever written in this phase.

The contract is `AGENTS.md`; this plan does not override it.

## In scope

- Workspace, build, CI gate, Postgres test harness.
- `cdrack-core`: tag model, normalization, multi-disc, audio identity rules.
- Scanner and catalog with the identity ladder and missing tracks.
- Accounts, sessions, libraries, owners and read grants; admin pages.
- The design system and app shell.
- Browse (home, albums, artists, album page by disc, recently added),
  search.
- Streaming: original with range requests, Opus and MP3 320 transcodes,
  the transcode cache.
- The web player: queue, gapless, Media Session, accent backgrounds,
  ReplayGain setting (using tags already in the files).

## Out of scope (later phases)

Metadata editor and write-back, ReplayGain and lyrics jobs, playlists,
likes, friends, listens, scrobbling, stats, the API for Android, pairing,
Wrapped.

## Step 0: spikes (decide, then delete the spike code)

**S1, tags and identity (timebox 1 day).** lofty for reading tags,
symphonia for duration and stream info.

Pass criteria:
- FLAC (Vorbis comments, embedded pictures), MP3 (ID3v2.3 and 2.4, APIC),
  plus M4A and Opus/Ogg for safety: every field the model needs is read.
- Multi-value artists, `ALBUMARTIST`, `DISCNUMBER` with and without
  `n/total`, `DISCTOTAL`/`TOTALDISCS`, `DISCSUBTITLE`, `COMPILATION`, sort
  tags, MusicBrainz ids, existing ReplayGain and lyrics tags.
- FLAC STREAMINFO MD5 equals across a retag, a rename and a re-encode at
  another compression level; the MP3 payload hash equals across a retag
  (ID3v2.3 to 2.4, padding change, APE tail added).
- Speed: a cold scan of 10k tracks over a local disk in minutes, a warm
  rescan in seconds.

Corpus: synthetic files generated in tests (no personal data in the repo),
plus a structure-only report from the real library (step 3) to check what
the household's tags actually look like.

**S2, the player island (timebox 1 day).** A throwaway page with HTMX
boosted navigation and a persistent player outside the swap target.

Pass criteria:
- Playback continues across 20 navigations, back and forward included.
- Gapless between two FLAC tracks of a live album in Chromium and Firefox
  (Zen); if `<audio>` preloading is not gapless enough, Web Audio decides.
- Media Session controls work from the OS and a phone lock screen.
- Works under the strict CSP.

Record both outcomes as decisions in `AGENTS.md`.

**Done 2026-11-20.** S1: decisions 22 and 23 (identity holds; lofty only
through the format types without implicit conversions, every write
verified). S2: decisions 24 and 25 (MSE with FLAC in fMP4 is sample-exact
in Chromium; the boosted shell keeps playing).

The owner repeated the S2 check in Zen (Firefox 160) the same day: MSE
with FLAC in fMP4 sample-exact there too, Opus on the web not gapless (see
decision 24). The `spikes/` directory is deleted.

## Step 1: workspace

- Cargo workspace (`core`, `server`; `client` and `ffi` join in phase 4),
  edition 2024, pinned stable toolchain, AGPL-3.0-or-later.
- `Makefile`, `docker/` (dev with bacon + Postgres, local image build,
  Dockerfile with ffmpeg), `deploy/` production example behind Traefik,
  CI on push, release on `v*` tag, all in calzone-server's shape.
- Server answers `/healthz` and runs migrations.

**Done 2026-11-20.** fmt, clippy `-D warnings` and the tests (config units,
`/healthz` and migrations against Postgres 17) pass; the binary starts,
answers `/healthz`, refuses a missing cache dir and stops on SIGTERM.

## Step 2: core

- `tags`: the raw tag bag as read, lossless.
- `model`: effective track (title, artists, album, album artist, disc,
  track, year/date, genres, compilation, sort names, MB ids, RG values,
  lyrics presence) built from the tag bag, with the overlay merge as an
  empty hook for phase 2.
- `album`: grouping rules. Same MusicBrainz release id, or else same
  normalized album artist + album title + directory family; discs from
  `DISCNUMBER`, folder names like `CD1`/`Disc 2` only as a fallback.
- `identity`: the rules of decision 5.
- Tests over synthetic tag bags, including the multi-disc edge cases.

**Done 2026-11-20.** Decisions 26 to 28. 54 core tests: Picard-style FLAC,
ID3v2.3 and 2.4, Opus gains, bag priority; disc folders, sibling `(CD1)`
folders, title suffixes, compilations, partly tagged releases, duplicate
copies; identity across ID3v2/ID3v1/APE/Lyrics3 variants and hostile
headers; the ladder by example and over 2000 random rescans.

## Step 3: scanner and catalog

- Migrations: libraries, roots, tracks (identity, state, path, size,
  mtime, effective fields), albums, discs, artists, links, cover art refs.
- The ladder: unchanged / moved or retagged / new / missing / duplicate.
- Cover art: embedded picture or `cover.*`/`folder.*`, thumbnails into the
  cache dir, accent color extracted and contrast-checked.
- Scheduled and on-demand scans, progress shown in the admin pages.
- `cdrack-server report <root>`: a structure-only report of a real library
  (counts, which tag keys appear, disc patterns, formats, sample rates,
  albums the grouping rules split or merge oddly), no titles or names.
  The owner runs it on the real library before step 3 is called done.

**Built 2026-11-20** (decision 29); done when the owner's report is in.
80 tests: core units, scanner units, and end to end over real FLAC and
LAME MP3 files (first scan, rescan reads nothing, move and retag keep ids,
missing and back, unreadable file, vanished mount, lock, folder checks,
the report leaks nothing). Scan progress is in the `scans` table; the
admin page that shows it is step 4. To do for the owner:
`make report CDRACK_MUSIC_DIR=/absolute/path/to/music` (the dev
container, music mounted read-only; no database used) and paste the
output.

## Step 4: accounts, libraries, admin

- Argon2id passphrases, sessions, CSRF, first admin from the CLI.
- Admin pages: users, libraries (roots as declared by the operator, owner,
  read grants), scans, duplicates and missing tracks (view only in this
  phase).

**Done 2026-11-20** (decision 30). 94 tests, 8 of them through the router:
sign-in and out, cross-site writes refused, throttling, admin-only pages,
accounts from the admin pages (create, reset, disable, last-admin guard,
escaping), passphrase change ending other sessions, owners and readers,
the library page following a background scan and showing missing tracks.
Pages checked in headless Chromium at 360 and 1280 px.

## Step 5: design system and shell

- Tokens (color roles, type scale, radii, spacing, motion durations and
  easings), base, components, all semantic.
- Shell: sidebar (desktop) / bottom nav (phone), main region, player bar.
- Accent: one custom property per page fed by the album or artist accent,
  used for hero gradients and the player tint, with motion between pages.
- Light theme as a second theme proves the tokens are complete.

**Done 2026-11-20** (decision 31). 100 tests, including the template and
stylesheet rules and the shell through the router. In headless Chromium
at 360 and 1280 px in both themes: no overflow, no console errors or CSP
violations, the same player node across 10 boosted navigations with back
and forward, nav highlight and accent following the page, a refused form
showing its reason. The browser check caught one real bug (the tab bar
showing on desktop through a later cascade layer), fixed.

## Step 6: browse and search

- Home (recently added, jump back in placeholder until listens exist,
  random albums), albums grid with sort and filter (format, year, genre),
  artists, artist page, album page grouped by disc with disc subtitles.
- Search across tracks, albums and artists (Postgres FTS + pg_trgm, typo
  tolerant, results as you type).
- Measured against a generated 200k-track catalog: every page under
  100 ms server time.

**Done 2026-11-21** (decision 32). Tests over real scanned files: only
readable music shows anywhere (pages, search, covers), discs and
subtitles in order, filters and sorting, search with accents, prefixes
and typos, a wiped cache coming back. The perf test passes at 200k tracks
(slowest page 64 ms). In headless Chromium at 360 and 1280 px in both
themes: no overflow, broken images or console errors; search as you type
keeps focus; filters apply on change.

## Step 7: streaming

- Original: range requests, correct content types, authorization per
  library grant.
- Player delivery (decision 24): FLAC as fragmented MP4 by stream copy,
  with the exact sample count in the track metadata; MP3 decoded by ffmpeg
  using the LAME gapless header, trimmed to the exact length, sent as FLAC
  in fMP4. Verify MP3 gapless with real LAME files and the image's ffmpeg
  before claiming it.
- Transcodes: ffmpeg to Opus 160 or MP3 320, streamed while encoding,
  cached by (identity, profile), size-capped LRU in the cache dir.
- Never opens a library file for writing (a test asserts the server
  process cannot, with a read-only mount in the smoke test).

**Done 2026-11-21** (decision 33). MP3 gapless verified with the image's
ffmpeg and real LAME: exact sample count, zero offset. Tests (114 in all)
over read-only library files: ranges, access, a planted symlink refused,
FLAC bit-identical through the player stream, MP3 exact, Opus and MP3
transcodes, a shared job for concurrent listeners, eviction, the 503
without ffmpeg. Chromium's MSE accepts the player stream and buffers the
exact length.

## Step 8: the web player

- Queue (play album from disc 1 or any track, play next, add to queue,
  shuffle, repeat), gapless through the MSE engine of decision 24 with the
  two-element fallback, Media Session, keyboard shortcuts (space, arrows,
  as in common players).
- Quality setting (original, Opus, MP3 320; the transcodes labeled as not
  gapless in the browser, decision 24) and ReplayGain setting (off, track,
  album, auto) stored per user.
- Now playing view with large art and accent background.

**Done 2026-11-21** (decision 34). Gapless measured in headless Chromium
for FLAC and real-LAME MP3 (sample-exact boundary, no gaps); a 23 MB track
within the buffer budget; navigation, queue, panel, shortcuts, restore and
the Opus engine checked; 116 tests. The owner's checks for step 9: play a
live album (gapless) in Zen and on the phone, the lock screen controls,
and an album with mixed sample rates.

## Step 9: deploy and hand-off

- SIGTERM shutdown, `deploy/README.md` (config, ports, DNS, volumes: the
  library read-only, cache read-write, backups, upgrades).
- Exit criteria: the real library scanned and its report reviewed, every
  multi-disc album grouped correctly or listed for phase 2's editor, the
  household plays music in the browser for a week.

**Prepared 2026-11-21.** `deploy/README.md` complete (install, volumes,
every setting, DNS, verify, backups, upgrades, commands, troubleshooting);
`README.md` with screenshots of a made-up demo library; `.dockerignore`
(no `target/`, `data/` or `.env` in the image context); `make up` creates
its data folders as the user and the local stack defaults to plain-http
cookies; `X-Robots-Tag: noindex`; round buttons keep their shape when
focused. Open: the exit criteria above, which are the owner's.
