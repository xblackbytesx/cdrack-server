# CDRack server: agent guide and decision register

CDRack is a self-hosted music system for a household and its friends: a
polished, opinionated player in the browser and on Android, on top of a
server with strong organization, smart filtering, playlists, sharing, play
stats and a deliberate metadata editor. Server and clients are built
together so they fit seamlessly.

This repo holds the shared core, the server (scanner, catalog, streaming,
the web app, the API), and the client and FFI crates the Android app runs
the core through. The Android app lives in its own repo,
[cdrack](https://github.com/xblackbytesx/cdrack), with its own `AGENTS.md`
(app decisions A1 and up). This file is the contract for both repos.

Record decisions here when they are made, with the date and the reason, and
keep it true to the code: mark what is planned as planned. Never use em
dashes. The finished phase plans are in `docs/plans/`; where a plan and
this file differ, this file wins.

## Status

Version 0.9.3. Built in six phases, each planned in `docs/plans/`:

1. Browse and play: scanner, catalog, accounts, the design system, search,
   streaming and the gapless web player (decisions 1 to 34).
2. The metadata editor: the overlay, changesets, issues, writing to files
   with undo, ReplayGain measuring and lyrics (decisions 35 to 43).
3. Listening: the listen log, likes, playlists, friends and sharing, smart
   playlists, Last.fm and the stats dashboard (decisions 44 to 56).
4. The Android app: devices and pairing, sync, streams and downloads for
   phones, and the `cdrack-client` and `cdrack-ffi` crates (decisions 57
   to 73, app decisions A1 to A24).
5. The yearly review on the web and the phone (decisions 74 to 84).
6. Artists and recommendations: the optional greeting, artist matching
   with MusicBrainz and its differences, recommendations from
   ListenBrainz (decisions 91 to 97, app A31 and A32).

Between phases 5 and 6: cover files and `.lrc` files from "Write to files", the
lyrics lookups page (decisions 85 to 87), the public release under
the AGPL with CI on GitHub and the demo library (decision 88), and
Manage with lyrics looked up by hand (decisions 89 and 90). Releases:
`.github/workflows/ci.yml` runs on every push, and a `vX.Y.Z` tag runs
`release.yml` (lint, tests with Postgres and ffmpeg, an amd64 and arm64
image on `ghcr.io/xblackbytesx/cdrack-server`, and a GitHub release).

## Architecture

```
            browser (HTMX shell + player island)        Android app
                         |  in-process                        |  HTTP API + device token
                         v                                    v
   +---------------------------- cdrack-server ------------------------------+
   |  web pages  |  /api/v1  |  stream + transcode  |  jobs (scan, RG, lyrics) |
   |                        domain service                                    |
   |      Postgres (catalog, overlay, users, grants, listens, playlists)      |
   +--------------------------------------------------------------------------+
         |  read-only by default                        |  read-write
     library roots (originals, holy)            cache dir (transcodes, art, waveforms)
```

## Crates

- `cdrack-core`: pure, no IO. Built: `tags` (raw tag bag), `model`
  (effective track, overlay hook), `album` (grouping, discs, issues),
  `identity` (audio identity over a `Source` trait, the ladder),
  `stream` (exact sample counts), `accent`, `normalize`, `genres`,
  `overlay` (the owner's edits and `effective`, phase 2), `editor`
  (labels, typed values, shared values, helpers, album effects),
  `tagwrite` (which keys each field writes per format, ID3v2.3 limits),
  `lyrics` (LRC parsing), `api` (the `/api/v1` types, phase 4).
  Planned: smart
  playlist rules, quality selection. Shared with Android through
  ffi.
- `cdrack-server`: storage (sqlx, Postgres), scanner, jobs, streaming and
  transcoding, auth, the web app (askama templates + HTMX), the API. The
  binary. Built: `probe` (lofty reader), `walk`, `scan`, `art`, `report`,
  `lyrics` (which lyrics a track shows, the owner's text, LRCLIB),
  `loudness` (decode and measure, EBU R128), `jobs` (the background
  ReplayGain queue and runners),
  `write` (one file's tags, edited in memory, checked, replaced
  atomically; undo), `writeback` (batches, journal, catalog in step),
  `changesets` (the owner's edits: stage, apply, revert), `editor`
  (selection, batch form, helpers, review), `issues` (what the owner
  fixes: albums to look at, compare, relink, purge),
  `accounts`, `devices` (pairing and device tokens, phase 4), `sync`
  (the phone's catalog mirror, phase 4),
  `libraries`, `throttle`, `web` (sign-in, settings, admin
  pages; askama templates in `templates/`, embedded `static/`), `cli`,
  `config`.
- `cdrack-client` (phase 4): the phone's SQLite store, sync, the listen
  queue, downloads (plan, fetch with resume, check, prune, cap), browsing
  and offline search over the store, pairing. Built: `store`, `sync`,
  `listens`, `downloads`, `browse`, `pairing`.
- `cdrack-ffi` (phase 4): UniFFI 0.32 bindings over the client (Kotlin
  package `nl.cdrack.ffi`, `uniffi.toml`), plus the JNI entry
  `nl.cdrack.ffi.Tls.init(context)` for the platform verifier
  (`kotlin/nl/cdrack/ffi/Tls.kt`). Certificates: the app hands the
  phone's trust store (`AndroidCAStore`) to `set_trust_roots` at start
  and rustls verifies against it (`client::tls`); the platform verifier
  is only the fallback when no roots are set (tests, desktop). Through
  it, Android's revocation checker could fetch a revocation list during
  the handshake and outlast the 15 s connect timeout (2026-11-24, the
  first phone: http by IP paired, https by name timed out).

## Build and verify

Same shape as calzone-server: every `make` target runs through docker
compose, no host toolchain needed. `make test`, `make lint` (rustfmt check
plus clippy `-D warnings`), `make dev`; `make image`/`up`/`down` smoke-test
the production image from `./.env`. Integration tests (`*_pg.rs`) create
and drop their own database under `CDRACK_TEST_DATABASE_URL` and SKIP when
it is unset; CI runs them against Postgres 17 (an embedded Postgres 17 in
the sandbox). `docker/Dockerfile` must COPY every workspace member's
manifest; CI checks it. The production and dev images carry ffmpeg. UI
is verified with headless Chromium at 360 and 1280+ px in both themes: no
CSP violations, no script errors, no page wider than the viewport, the
player node kept across boosted navigation (the sandbox script lives in
the scratchpad; the rules it checks are decision 31). `tests/ui_rules.rs`
checks the templates and stylesheet without a browser. `tests/perf_pg.rs`
(ignored by default, release build) seeds a 200k-track catalog and fails
if any browse page takes 100 ms or more; its `explain` test, with
`CDRACK_PERF_DB` set, keeps a seeded catalog and prints query plans
(`CDRACK_PERF_SQL`) or per-statement timings of real page requests
(`CDRACK_PERF_PAGES`).

`make android-core` (Docker, `docker/Dockerfile.android-core` running
`docker/build-android-core.sh`) builds what the app takes into `dist/`:
the libraries per ABI, the Kotlin bindings with `Tls.kt`, and a host
library for the app's JVM tests. The app's CI runs the same script.
The phone's libraries by hand: `cargo ndk -t arm64-v8a -t x86_64 --platform 35 -o
<dir> build --release -p cdrack-ffi` with NDK r27d (`ANDROID_NDK_HOME`);
CI builds them (`android-libs` in both workflows). Kotlin bindings come
from an unstripped (debug) host build: `cargo run -p cdrack-ffi --features
cli --bin uniffi-bindgen -- generate --library
target/debug/libcdrack_ffi.so --language kotlin --out-dir <dir>`. The
client's tests (`crates/client/tests`) run the real server on a socket
with the server's test harness, so they need `CDRACK_TEST_DATABASE_URL`
like the server's.

Runtime: `DATABASE_URL`, `CDRACK_BIND` (`0.0.0.0:8080`), `CDRACK_CACHE_DIR`
(`/cache`, must take a write or the server refuses to start),
`CDRACK_ALLOW_FILE_WRITES` (off), `CDRACK_SCAN_INTERVAL` (`1h`, or `off`),
`CDRACK_SCAN_WORKERS` (4), `CDRACK_COOKIE_SECURE` (on),
`CDRACK_BEHIND_PROXY` (off), `CDRACK_FFMPEG` (`ffmpeg`),
`CDRACK_TRANSCODE_CACHE` (`20G`), `CDRACK_TRANSCODE_JOBS` (2),
`CDRACK_JOB_WORKERS` (1; ReplayGain measuring, `0` off), `CDRACK_LRCLIB`
(off; lyrics lookups at LRCLIB), `CDRACK_LRCLIB_URL` (`https://lrclib.net`). Commands: `serve` (default), `user add <name>
[--admin]`, `user reset`, `user list`, `library add`, `library list`,
`scan [<library>]`, `report <folder>` (no database). The library is mounted read-only at
`/music`. Traefik's gzip middleware is left off in `deploy/`: audio must
not be recompressed. The server's own `CompressionLayer` will be scoped to
pages in step 7 for the same reason.

## Decisions

Settled 2026-11-20:

1. **Two repos, built together.** `cdrack-server` (Rust + HTMX) and `cdrack`
   (Android, Kotlin + Compose, no Play Services). AGPL-3.0-or-later. Server
   first; the web app is a full client, not an admin afterthought.
2. **The server owns the facts; clients own the playback device.** Server:
   catalog, search, metadata overlay and editor, ReplayGain analysis,
   lyrics lookup, transcoding, accent colors, listens, scrobbling, stats,
   Wrapped, playlists, sharing, pairing. Clients: playback engine, queue,
   gapless, quality choice, applying ReplayGain (or not), downloads, stream
   cache, data management, offline listen queue, lyrics display.
3. **Our own API; no Subsonic in the core.** The web app calls the domain
   service in-process; Android uses `/api/v1`. An optional Subsonic door may
   come later as an adapter on the domain service (the CalZone DAV door
   pattern). Nothing else may depend on it.
4. **Original files are holy.** The library is mounted read-only by default.
   Transcodes, art thumbnails, waveforms and any derived files live in a
   separate cache directory and never displace or sit next to originals.
   CDRack writes to a library file only in the explicit write-back action
   (decision 8), which also needs a read-write mount and
   `CDRACK_ALLOW_FILE_WRITES=true`. Both are declared by the operator, never
   inferred.
5. **Tracks are identified by their audio, not their path or tags.**
   - FLAC: the STREAMINFO MD5 of the decoded audio (stable through retags,
     renames, moves and re-encodes at another compression level). When an
     encoder left it zero, fall back to the MP3 rule.
   - MP3 and others: SHA-256 over the audio payload, skipping ID3v2, ID3v1
     and APE tag blocks.
   - The scanner's ladder: same path, size and mtime means unchanged (no
     hashing); else an identity match means moved or retagged (the track
     keeps its id, edits, playlists and listens); else it is new.
   - A track whose file is gone becomes `missing`, not deleted. It keeps
     its history and can be relinked by hand; purging is an explicit
     owner action.
   - Two files with the same identity are two tracks when both paths
     exist (the same master on an album and a compilation is normal). The
     identity only links a new path to a track whose old path is gone. The
     owner sees same-audio pairs as information, never as a forced choice.
     (Refined 2026-11-20 after S1.)
6. **Libraries, owners, grants.** Only an admin creates a library (one or
   more root folders the operator declares). Each library has exactly one
   owner, the only user who can edit its metadata; the admin assigns the
   owner. Other users get a read grant per library. Users browse the merged
   contents of every library they can read. Playlists, likes, listens and
   stats belong to the user, never to the library.
7. **Edits are an overlay, applied deliberately.** File tags are read as
   they are. The owner's edits are stored as a field-level overlay keyed by
   track id (refined 2026-11-21: two tracks may share an identity, decision
   5, and an edit to one must not reach the other; the scan ladder carries
   the id through moves and retags); effective tags = file tags + overlay,
   merged in core.
   Edits start as a staged changeset showing a per-track diff; nothing
   applies until the owner presses Apply. Batch edits (one field across
   selected tracks, cover art for a selection) are first-class. Every
   applied changeset is kept in history and can be reverted.
8. **Writing to files is a separate, explicit, batchable action.** "Write
   to files" takes a selection (track, album, whole changeset, everything
   pending) and rewrites tags with lofty. Before each write the original
   tag block is journaled, so any write can be undone. After a write, the
   overlay fields that now match the file are cleared. Audio bytes are
   never touched, so identity (decision 5) survives. How lofty is used is
   decision 23.
9. **The only automatic additions are ReplayGain and lyrics, and they go to
   the database.** Background jobs may compute ReplayGain 2.0 (EBU R128,
   track and album) and fetch lyrics. They store results in the database
   only. Embedding them into files goes through decision 8 like any other
   edit. Values already in the files always win over computed ones unless
   the owner chooses otherwise. Nothing else changes without the owner.
10. **ReplayGain is computed in Rust.** symphonia decodes, the `ebur128`
    crate measures; no rsgain binary. Playback honors ReplayGain only when
    the client setting is on (web and Android each have the setting:
    off, track, album, auto).
11. **Lyrics: local first, then LRCLIB.** Embedded lyrics and `.lrc`
    sidecars win; otherwise a job asks LRCLIB (open, synced lyrics, no
    key). Results are stored, never written to disk automatically.
12. **Streaming qualities.** Original (FLAC or whatever the file is), Opus
    (default 160 kbps) and MP3 320. Transcodes come from ffmpeg (the only
    external binary, shipped in the image), streamed while encoding and
    kept in a size-capped cache. Clients choose by setting and by network
    (Wi-Fi, mobile, metered).
13. **Listens are one log.** Clients report listens to the server (Android
    queues offline and syncs). The server is the only scrobbler (Last.fm,
    later ListenBrainz) and the listen log feeds stats, the dashboard and
    Wrapped.
14. **Social stays inside the server.** Friends are mutual links between
    users of this server. Nothing is ever public: no share links, no
    anonymous pages. Stats dashboards have a privacy scope per user: just
    me (default), friends, everyone on the server.
15. **Playlists.** Manual and smart (stored rule trees compiled to SQL).
    Each playlist is private, shared read-only, or collaborative (chosen
    per playlist); collaborators can add and remove, only the owner deletes
    or renames.
16. **Accounts and pairing.** Local accounts with an Argon2id-hashed
    passphrase, created by an admin; no sign-up, no external login
    providers for now. Phones pair through a QR/code shown on the phone and
    approved in the logged-in web app; each device gets its own token,
    listed, renamable and revocable in settings.
17. **Accent colors are computed on the server.** At scan time the server
    extracts a palette from each cover and stores a contrast-checked accent
    so the web and Android tint identically.
18. **The design system is semantic, playful and themeable.** New for
    CDRack (not the WordWarZ set), dark-first. Semantic component and role
    classes (`player-bar`, `cover-card`, `track-row`, `shelf`, `hero`...),
    never utility classes. Tokens drive theming; the album accent flows in
    through one custom property mixed with `color-mix()`. Motion is part of
    the system (named durations and easings, `prefers-reduced-motion`
    honored). Mobile-first and intrinsic, as in the earlier projects.
19. **The web shell keeps playing.** HTMX boosted navigation swaps only the
    main region; the player bar and queue are one persistent JS island
    outside it (playback engine: decision 24; Media Session API). Strict
    CSP, no inline script or style.
20. **Scans are polled, not watched.** Library roots may be NFS, where
    inotify does not work. Scans run on a schedule and on demand, and are
    cheap thanks to the size+mtime short cut (decision 5).
21. **Multi-disc albums are first-class.** Disc number, disc total and disc
    subtitle are part of the model; album pages group by disc; queues and
    album ReplayGain span all discs.

Settled 2026-11-20 by the spikes:

22. **S1: tags and identity hold.** lofty 0.25 reads every field the model
    needs from FLAC (Vorbis comments) and MP3 (ID3v2.3 and 2.4): multi-value
    artists, album artist, track and disc numbers with totals, disc
    subtitle, compilation, sort names, dates, MusicBrainz ids, ReplayGain,
    lyrics (Vorbis `LYRICS`, ID3 `USLT`), pictures. The identity of decision
    5 survived every case tried: re-encode at three block sizes, retag with
    a 400 KB cover, padding changes, rename and move, a leading ID3v2 on a
    FLAC, ID3v2.3 to 2.4, APEv2, ID3v1 and Lyrics3v2 tails; a zeroed FLAC
    MD5 falls back to the frame hash, which survives retags. Speed with
    warm page cache: 3.7k files/s with tags, art and identity, 116k files/s
    stat-only rescan, 900 MB/s MP3 payload hashing; the cold scan of the
    real library is bound by disk or NFS reads, mostly the MP3 payloads.
    Known gaps: M4A and Ogg/Opus originals untested (no encoder in the
    sandbox; the step 3 report shows whether the library has any).
23. **lofty is used one way only.** S1 showed that lofty's convenient paths
    change tags nobody asked to change:
    - the generic `Tag` API dropped an unknown Vorbis key (`MY_CUSTOM`) and
      renamed `Comment` to `COMMENT`;
    - default parsing rewrote `DISCNUMBER=2/3` into `DISCNUMBER=2` +
      `DISCTOTAL=3` and `TRACKNUMBER=03` into `3`, on read and so on save;
    - saving an ID3v2.3 file with default options upgraded it to 2.4, and
      2.3 cannot hold 2.4-only frames (`TSST` disc subtitle, `TSOP`).
    So: reads and writes go through the format types (`FlacFile` +
    `VorbisComments`, `MpegFile` + `Id3v2Tag`) with
    `ParseOptions::implicit_conversions(false)`, and ID3v2 is saved in the
    version the file already has. The raw tag bag is what the file says;
    normalizing (`2/3`, leading zeros, key case) is `cdrack-core`'s job.
    Every write is verified: re-read the raw tags, and if anything beyond
    the intended fields differs, restore the journaled original and report
    it. An edit to a 2.4-only field on a 2.3 file is refused with an
    explanation; upgrading the file to 2.4 is its own explicit choice.
    lofty's MP3 duration was 29 ms short on a LAME file, so exact lengths
    come from STREAMINFO and the LAME header, not from lofty's duration.
24. **S2: the web player streams through MSE.** One `<audio>` element fed by
    Media Source Extensions, one SourceBuffer; each track is appended at a
    running offset with an append window cut to its exact sample count,
    which the server sends with the track. The server delivers FLAC as
    fragmented MP4 by stream copy (no re-encode, originals untouched).
    Measured with a continuous tone split over two files, in Chromium 159
    (sandbox) and Firefox 160: MSE with FLAC in
    fMP4 is sample-exact (no gap, no click) and streams in both; two
    `<audio>` elements leave a 7 to 14 ms gap; decoding whole tracks with
    Web Audio is sample-exact for FLAC but holds about 200 MB of samples
    per 10 minutes of music, so it is not the engine. Browsers without
    FLAC-in-MP4 MSE fall back to two elements (not gapless). Firefox reports no
    MSE support for `audio/mpeg`, which does not matter: MP3 is never fed
    to MSE as MP3 (below).
    Open, not settled by the spike:
    - MP3 originals: browser decoders keep 1152 extra samples, so the
      server decodes MP3 (FFmpeg reads the LAME gapless header) and sends
      FLAC in fMP4. With the spike's synthetic encoder a hole of about
      10 ms remained in both browsers, the same shape, so it points at the
      test file, not the engine; verify in step 7 with the image's ffmpeg
      and real LAME files before calling MP3 gapless. Settled in step 7:
      exact (decision 33).
    - Opus on the web is not gapless: Chromium clicks at the boundary, Firefox
      clicks repeatedly there (WebM and fMP4 alike). The web player
      defaults to Original; Opus and MP3 320 stay selectable as data
      savers, labeled as not gapless in the web player. Android plays Opus
      through Media3 (phase 4) and is measured there.
25. **S2: the shell pattern.** `<body hx-boost="true" hx-target="#main"
    hx-select="#main" hx-swap="outerHTML">`, `hx-history-elt` on `#main`,
    the player island outside it, htmx 2 configured with
    `includeIndicatorStyles: false` and `allowEval: false`. Verified over
    25 navigations including back and forward: the same audio element kept
    playing, the player bar was never replaced, history restored the right
    page, zero CSP violations. (The history cache was later turned off,
    decision 34.) Test harness note: Playwright's in-page
    polling (`wait_for_function`) uses eval and is blocked by our CSP, so
    tests poll with `evaluate` from outside.

Settled 2026-11-20 in step 2 (core):

26. **How tags are read into the model.** The reader fills one raw bag per
    tag block (keys as written; ID3v2 by frame id, described frames as
    `TXXX:<desc>` and similar); bags are passed in priority order (ID3v2,
    APE, ID3v1) and each field takes the first bag that has it. Values are
    shown as tagged; only numbers, dates, flags, MusicBrainz ids (UUIDs
    only, lowercased) and gains are parsed. Artists are never split from a
    string (`AC/DC`): the list is `ARTISTS` when present, else each
    `ARTIST` value. Genres split on `;` and ID3 numeric genres are looked
    up. ReplayGain accepts `dB` suffixes and decimal commas; Opus `R128_*`
    gains are converted to the ReplayGain reference. An explicit
    `DISCTOTAL`/`TRACKTOTAL` wins over `n/total`. MP4 atoms are read into
    the bag but not interpreted until the library report shows M4A files.
    Sort keys use the sort tag, else drop a leading article (English for
    now; a setting later).
27. **How albums are grouped.** An album's folder family is its directory
    with a disc folder (`CD1`, `Disc 2 - Live`) folded into the parent and
    a disc suffix on the folder name (`Album (CD1)`) removed. Within a
    family, the same MusicBrainz release is one album; otherwise the same
    folded album title (disc suffix removed) and album artist tag. Tracks
    without an album artist tag, or without a release id, join the one
    matching album in the family if there is exactly one. Without an album
    artist tag the album artist is the shared track artist, else Various
    (also when most tracks carry the compilation flag). Disc numbers come
    from tags, then disc folders, then title suffixes. Sibling folders
    without a disc marker in their names (`Album/Acoustic` and
    `Album/Electric`, `Album/1` and `Album/2`) join their parent's family
    when the tags prove one album: the same title and album artist, every
    track's disc number from its tags, one disc per folder, no disc in two
    folders, declared disc totals agreeing (added 2026-11-21 after the
    owner's report: 5 of 8 same-title groups were such splits). The same
    release in two families stays two albums (a FLAC and an MP3 copy). Albums carry
    issues for the owner, never acted on: missing discs, missing tracks
    up to the declared total, duplicate positions, disagreeing disc totals,
    discs taken from folders or titles, unnumbered tracks, the same release
    elsewhere. The step 3 report counts them on the real library.
28. **Identity and ladder details.** Identities are strings:
    `flac-md5:`, `audio-sha256:` (payload between the tags) and
    `file-sha256:` for Ogg, MP4 and unrecognized files, which keep their
    tags inside the stream; those are marked as not surviving a retag until
    a rule for them is measured. The container is sniffed from the bytes,
    never the extension. The ladder (`identity::reconcile`) claims by path
    first (size and mtime equal: unchanged, no hashing; same identity:
    retagged, or back from missing), then pairs remaining files with
    unclaimed tracks of the same audio as moves, preferring the same file
    name, then the same folder. A path whose audio changed (a re-rip) is a
    new track and the old one goes missing, relinkable by hand, as decision
    5 says. A randomized test checks that every found file lands exactly
    once and no present track vanishes.

Settled 2026-11-20 in step 3 (scanner and catalog):

29. **How scans behave.**
    - Walk: audio by extension (`flac`, `mp3`, `m4a`, `mp4`, `aac`, `ogg`,
      `oga`, `opus`; the container is still sniffed), cover images by name.
      Hidden entries, `@eaDir`, `#recycle`, `#snapshot`, `$RECYCLE.BIN` and
      `lost+found` are skipped; symlinks are not followed.
    - Safety first: a folder that cannot be read fails the scan, and so
      does a root that comes back empty while the catalog has tracks there
      (a missing mount is not a deleted library). An unreadable file
      leaves its track as it was. Nothing is marked missing on doubt.
    - One scan per library at a time (a Postgres advisory lock); scheduled
      every `CDRACK_SCAN_INTERVAL`, first 10 s after start; on demand with
      `scan`. Progress and results go to the `scans` table; scans cut off
      by a restart are marked interrupted.
    - Writes in one transaction: moved tracks first get a placeholder path
      so swaps never collide; then the whole library is regrouped (albums,
      discs, positions, artist links). Albums are matched across scans by
      their grouping key; "recently added" is the earliest track's arrival,
      so it survives a regrouping.
    - Artists are keyed by folded name and shared across libraries; a
      MusicBrainz id is stored but is not the key (partly tagged libraries
      would otherwise split one artist in two).
    - Covers: a `cover`, `folder`, `front` or `album` image (in that order,
      the album folder before disc folders), else the first embedded front
      cover, else any embedded picture. Content-addressed by SHA-256 in
      `<cache>/art`, JPEG thumbnails at 256, 512 and 1024 px (never
      upscaled), redone only when the source changes. Sources over 50 MB
      or 12000 px are refused.
    - Exact lengths: FLAC from STREAMINFO; MP3 from the LAME header as
      `frames * 1152 - delay - padding`, which matched the sample count
      exactly for a real libmp3lame encode (test) and FFmpeg's decoder
      (sandbox check). Gapless playback itself is still step 7's to verify.
    - Libraries are declared with the CLI until the admin pages (step 4):
      folders absolute, existing, readable, and apart from the cache and
      from each other.
    - The report prints counts and allowlisted field names only; ID3
      descriptions (`COMM`, `USLT`) are dropped and anything outside the
      allowlist shows as `<other>`. A test asserts no title, name or path
      appears.
    - The owner's library report, 2026-11-21 (11790 files, 282 GB over
      NFS, 10 minutes cold): 891 albums, 32 multi-disc; FLAC 11210, MP3
      556, M4A 6; 250 FLACs without an MD5; 414 of 556 MP3s with LAME
      gapless info. What it changed:
      - 18 MP3s were "unsupported": identity demanded a frame sync right
        after the ID3v2 tags, while the stream parser already skipped
        junk. Both now share one finder (the first Layer III frame
        confirmed by the next, within 64 KB); files that sync at once keep
        their identity, padded copies get the same one as the clean file.
        Still-unsupported files are classed by what they start with.
      - The report names tags that are present but unusable (empty, `0`,
        a flag set to no, a non-UUID MusicBrainz id): about 1500 disc
        numbers and 303 release ids were counted absent with no reason
        shown.
      - Same title and artist in several folders (8 groups) and missing
        discs (9 albums) are explained by sibling folders, disc numbers
        apart, and folder name shapes (letters `A`, digits `9`, only disc
        words readable). The second report showed the split folders carry
        no disc words at all (plain names and bare numbers), so no name
        pattern was added: grouping joins sibling folders by the tags
        instead (decision 27). The other 3 groups overlap in disc numbers
        and stay listed.
      - The 6 M4A files (iTunes) made decision 26's MP4 mapping due: `©nam`,
        `©ART`, `©alb`, `aART`, `©day`, `©gen`, `cpil`, sort atoms and
        `©lyr` map to the model; `trkn` and `disk` (binary pairs) are
        decoded by lofty into `n/total`.
      - 41 FLACs have no title tag: a track without one shows its file
        name without the extension and a leading track number (`01 - `,
        `1-03. `). Stored as the track's title; the report still counts the
        tag as missing.
      - The first scan of a real library failed: "unsupported Unicode
        escape sequence". ID3v2.4 separates values with NUL and some
        taggers pad with it; Postgres refuses NUL in jsonb. The probe now
        stores each NUL-separated part as its own entry under the same key
        (as Vorbis holds several values), so readings are unchanged; a
        test scans such an MP3 into Postgres. The report never touches the
        database, which is why it did not show (v0.1.1).
      - Leftover tags (2026-11-21, for phase 2 step 5's cleanup): every
        file has one own tag (Vorbis in FLAC, ID3v2 in MP3, MP4 atoms);
        `core::leftovers` compares any other tag with it field by field
        through the model (agrees, adds, conflicts; an ID3v1 cut of 30
        characters agrees). The report counts per leftover kind and field,
        and the files whose only tag is a leftover. The owner's run: 1149
        FLACs carry ID3v2, 43 MP3s APE, 429 MP3s ID3v1; every MP3 has
        ID3v2; 1341 files have a leftover that adds or conflicts. In the
        FLACs, ID3v2 adds a track total to all 1149 and conflicts on album
        (318), genres (130), artists (56) and title (14). Every ID3v1 genre
        conflicted: the probe stored the genre byte as a number (`17`),
        not its name. Fixed; byte 255 and numbers outside the list mean no
        genre (a test reads such files). Rerun: 219 agree, 191 still
        conflict (ID3v1's fixed list cannot hold every genre; the cleanup
        removes ID3v1 either way, and it adds nothing).
      - The report shows progress and stops on Ctrl-C (also as PID 1);
        lofty's "ID3v2 cannot be rewritten" warning is silenced.

Settled 2026-11-20 in step 4 (accounts and admin):

30. **Accounts, sessions and the admin pages.**
    - The first admin comes from the CLI (`user add <name> --admin`); after
      that admins create accounts in the web app. Passphrases are
      generated (20 characters without look-alikes, about 99 bits) and
      shown once on a `no-store` page; people change theirs under Settings
      (at least 12 characters), which ends their other sessions. An admin
      reset or disabling an account ends all its sessions. The last enabled
      admin cannot lose admin rights or be disabled; nobody disables or
      demotes themselves.
    - Argon2id with the crate defaults (19 MiB, 2 passes); unknown names
      pay one verification against a dummy hash. Failed sign-ins are
      throttled in memory: 10 per account and 20 per address per 15
      minutes; the address is the peer, or the right-most `X-Forwarded-For`
      entry only with `CDRACK_BEHIND_PROXY=on`.
    - Sessions: 256 random bits in an `HttpOnly`, `SameSite=Strict` cookie
      (`Secure` unless `CDRACK_COOKIE_SECURE=off`), 30 days, stored only
      as SHA-256.
    - Every write needs a same-origin `Origin`, or `Sec-Fetch-Site:
      same-origin` when no Origin is sent; anything else is refused. CSP
      `default-src 'none'` with only `'self'` sources, `nosniff`,
      `frame-ancestors 'none'`, `referrer-policy: same-origin` (not
      `no-referrer`, which would make browsers send `Origin: null`).
    - Who reads a library: its owner and the accounts with a grant
      (`libraries::readable`, the filter for browsing, search and streaming
      in steps 6 and 7). Admins manage libraries but read only what they
      own or are granted. Making a reader the owner drops their grant.
    - Admin pages: libraries (create with folders, add a folder, owner,
      readers, scan now with the page refreshing while it runs, the last
      10 scans, albums with issues in words, missing tracks, same-audio
      groups; all read-only views) and accounts. Removing a folder is not
      offered: its tracks carry history; that comes with the explicit
      purge (decision 5). Forms that fail re-render with the reason;
      successful ones redirect with a fixed notice key, so no free text
      travels in URLs.
    - The pages use an interim semantic stylesheet until step 5; checked in
      headless Chromium at 360 and 1280 px (no overflow, no console errors,
      no CSP violations).

Settled 2026-11-20 in step 5 (design system and shell):

31. **The design system and the shell, as built.**
    - One stylesheet in cascade layers: tokens < base < layout < components
      < pages. Tokens: color roles (canvas, surface, raised, sunken, text,
      muted, faint, line, focus, positive, danger, warning, brand), a fluid
      type scale (steps -1 to 5), space, radii, shadows, motion (instant,
      quick, moderate, slow; standard, emphasized with a small overshoot,
      exit) and shell sizes. System fonts only; nothing external.
    - Themes redefine roles only. Dark is the default; light exists twice
      (chosen, and following the system), kept identical by a test that
      also checks every role is redefined. Each person picks system, dark
      or light under Settings (`users.theme`); the server writes
      `data-theme`, so no script or flash is involved.
    - The accent: `--accent-source` is a registered custom property
      (`@property`), so it animates between pages. Pages carry
      `data-accent="#rrggbb"` on `#main` (and on cards); `app.js` applies
      it through the CSSOM because the CSP forbids inline styles. Every use
      goes through derived roles (`--accent-wash`, `--accent-tint`,
      `--accent-player-tint`, `--hero-gradient`) whose strength each theme
      sets.
    - Motion: pages ease in on every swap, cards lift with the overshoot
      easing and pop their play button, the current nav icon pops, the
      playing track shows equalizer bars; `prefers-reduced-motion` turns
      durations to near zero and stops the bars.
    - The shell (decisions 19 and 25): sidebar from 48rem, a bottom tab bar
      below; `#main` is the only swapped region; the player bar sits
      outside it (controls inert until step 8). Only the layout layer
      decides which shell parts show: a component layer setting `display`
      would override it (found in the browser check). htmx 2.0.11 vendored
      (sha256 `d6fdc75f204e6bdefa99b69bf1e6d4ac69b8a364f77929f45c13476b4000f717`,
      checked by a test) with eval and script tags off, own origin only, a
      history cache of 20 and no reload on a history miss (a reload would
      stop the music), and 4xx/5xx swapped so refused forms show why.
      Errors are whole pages so a swap always finds `#main`; the issued
      passphrase page opts out of the history cache (`hx-history="false"`);
      sign-in and sign-out are full page loads.
    - Rules a test enforces: every class in a template is styled, no
      utility-style class names, no inline style, script or handler, no
      `hx-on`, no external URLs. The design reference at `/design` shows
      every role, the type scale and the components in the reader's theme.

Settled 2026-11-20 and 21 in step 6 (browse and search):

32. **Browse and search.**
    - Pages: home (recently added, a "jump back in" placeholder until
      listens exist, random albums; the hero takes the newest album's
      accent), albums (sort by added, title, artist or year; filter by
      format, decade and genre, applied on change; 48 per page), an album
      grouped by disc with subtitles, artists (album artists, round
      pictures from their latest cover), an artist (albums and "appears
      on"), search. Everything is filtered through `libraries::readable`;
      covers are served at `/art/{hash}/{size}` only to readers of an album
      that uses them, `private, immutable`.
    - Browse reads precomputed facts, never aggregates at request time:
      per album track count, length, formats, genres and folded sort keys
      (`COLLATE "C"`); per library its album artists with counts
      (`library_artists`) and its search vocabulary (`search_words`); all
      rebuilt by every scan's regroup. Filter choices are cached until the
      next finished scan. Thumbnails missing from the cache are made again
      by the next scan (the cache may be deleted at any time).
    - Search: core's fold in Rust (accents, case), a `simple` tsvector per
      track, album and artist. Every query word must match as a prefix, or
      as a near word: words of the reader's libraries within one edit (3
      to 4 letters) or two (5 and up) by `fuzzystrmatch`. Trigrams were
      tried first and could not forgive transposed letters ("lihgts" scored
      0.29 against "lights"). Exact prefix matches rank first, then
      `pg_trgm` word similarity to the whole query, over at most 300
      candidates per kind (a broad prefix narrows with the next keystroke).
      Results swap in as you type, the field keeps focus, the URL follows.
    - Performance (the 100 ms target, 200k tracks, 20k albums, 4k
      artists, sandbox Postgres 17): every page 4 to 64 ms. What it took:
      `plan_cache_mode = force_custom_plan` on every pooled connection
      (after five runs Postgres switched prepared statements to generic
      plans that scanned all tracks for a bound search: 110 ms down to
      40), pagination that picks ids by index before joining covers (the
      join made the planner sort the whole catalog: 185 ms down to 43),
      indexes matching the orderings, precomputed artist lists, and the
      facet cache. `tests/perf_pg.rs` keeps it honest.

Settled 2026-11-21 in step 7 (streaming):

33. **Streaming and transcoding.**
    - One route, `/stream/{track}/{original|player|opus|mp3}`, for readers
      of the track's library only; the file must resolve inside its
      library folder (a symlink planted later reaches nothing else). Audio
      and cover routes sit outside the compression layer; pages keep it.
    - Original: the file as it is, with ranges and conditional requests
      (tower-http `ServeFile`), opened read-only.
    - Player (decision 24): FLAC in fragmented MP4. FLAC is copied; MP3
      and others are decoded by ffmpeg and encoded to FLAC. Measured with
      the image's ffmpeg (5.1.9, bookworm) and real libmp3lame: decoded MP3
      has exactly the encoded samples and lines up at offset 0 (three
      lengths, a sweep signal); a FLAC through the player stream decodes
      bit-identical; Chromium's MSE accepts both streams and buffers the
      exact length. FFmpeg 5.1 refuses FLAC in MP4 without `-strict
      experimental`; it is passed. MP3 gapless is no longer open.
    - Opus 160 kbps (WebM) and MP3 320 kbps on request; an MP3 asked as
      MP3, or an Opus file asked as Opus, is the original (MPEG-1 Layer
      III cannot exceed 320 kbps; lofty's bitrate estimate reads a little
      high, so it is not consulted).
    - The transcoder: one ffmpeg per (audio identity, profile); its stdout
      goes to a `.part` file that every listener reads as it grows, so a
      track starts playing at once and three listeners share one encode.
      Finished files move into `<cache>/stream/<profile>/<xx>/<hash>.<ext>`
      and are served with ranges; reading marks them used; past
      `CDRACK_TRANSCODE_CACHE` the least recently used go (the file just
      made stays). At most `CDRACK_TRANSCODE_JOBS` encodes run at once.
      ffmpeg gets an argument list (no shell), `file:` inputs and a
      file-only protocol whitelist. Without a runnable ffmpeg, transcodes
      answer 503 and originals still play.
    - Tests run against read-only library files and check them unchanged;
      CI installs ffmpeg so the decode checks run there too.

Settled 2026-11-21 in step 8 (the web player):

34. **The web player.**
    - One island (`static/player.js`) outside `#main`: a queue in play
      order (play an album from any track, shuffle play, play next, add to
      queue, shuffle and repeat off, all, one), Media Session (metadata
      with art, play, pause, previous, next, seek, position), keyboard
      (Space or K, Left and Right 5 s, J and L 10 s, Shift+N and Shift+P,
      M), a now-playing panel with the queue in the playing album's colors,
      the playing row marked on any page, and the queue restored (paused)
      after a reload, per account, in localStorage.
    - The queue API (`/api/queue/album/{id}`, `/api/queue/tracks?ids=`)
      returns readable, present tracks with the exact sample count and
      rate, codec, cover, accent and ReplayGain values.
    - MSE engine (quality original, decision 24): tracks stream in as they
      download, each at the end of the previous one with an append window
      cut to its exact sample count; at most 45 s ahead and 15 s behind
      are kept (Chrome caps an audio SourceBuffer at about 12 MB), quota
      errors trim and retry. Queue changes cut the buffer at the first
      track that no longer follows and append the new one there; next and
      previous within the buffer are a seek, otherwise a fresh start.
      Seeking outside the buffer restarts the track at that point.
      Appends go in 512 KB slices with the budget checked before each, and
      the 45 s are also capped at 8 MB (hi-res FLAC keeps about 21 s). Found
      in Firefox, 2026-11-21: every track stopped at 0:45. The
      budget was only checked between downloaded chunks, and a browser may
      hand over the rest of a track in one chunk after a pause; one append
      larger than the SourceBuffer quota can never fit. Chromium accepted
      even a whole 23 MB track in one append, so the stall itself was not
      reproduced here; the browser check now simulates whole-track chunks
      and plays 55 s uninterrupted.
    - Element engine (Opus or MP3 quality, or no FLAC in MSE): two
      `<audio>` elements taking turns, the next one preloaded; not
      gapless, as the setting says.
    - Settings per account (`users.quality`, `users.replay_gain`): quality
      original, Opus 160 or MP3 320 (the transcodes labeled not gapless);
      ReplayGain off (default), track, album, or auto (album gain when the
      neighbors in the queue are from the same album). Gains come from the
      files' tags, are capped by the peak so nothing clips, and apply
      through the element's volume (never above 1).
    - Measured in headless Chromium: two tracks of one continuous sweep
      split off-frame (sample 132301) play as one buffered range of exactly
      6 s with the boundary at 132301/44100 s, for FLAC and for MP3 (real
      LAME); a sample-level probe on the output found no gaps and no
      discontinuities except whole 128-sample render quanta dropped by the
      main-thread probe itself, none at the boundary. A 23 MB FLAC (twice
      the SourceBuffer cap) plays within the budget and seeks to 270 s.
      Navigation (back included), play next, the panel, shortcuts, shuffle,
      repeat, restore and the Opus engine pass; no console errors, no CSP
      violations.
    - htmx's history cache is off (`historyCacheSize: 0`, amends decision
      25): back and forward fetch the page again and swap `#main` (pages
      take tens of milliseconds), never a full reload, so the music keeps
      playing. Snapshots had kept the accent styles set through the CSSOM,
      which the CSP then refused to restore; stripping them before the
      snapshot worked or not depending on what else listened (cause not
      found), so the snapshots went instead. No page markup is stored in
      the browser any more.
    - ReplayGain is applied only through the files' tags until phase 2's
      job computes missing values; gain changes at a gapless track
      boundary follow the playhead within about 100 ms.

Settled 2026-11-21 by the phase 2 spikes (S3 and S4):

35. **S3: tags are written to a copy, never in place.** Measured with
    lofty 0.25.5 on synthetic files shaped like the owner's report.
    - What lofty does on its own: it never reuses existing padding (its
      own TODO, issue 445), so nearly any edit shifts the audio, and it
      shifts it in place through a 64 KB buffer: a crash mid-write leaves
      a broken file. `MpegFile::save_to` re-encodes every tag in the file,
      untouched APE and ID3v1 tails included. It refuses to save a FLAC
      that starts with an ID3v2 tag (it can only strip one).
    - What holds when CDRack drives it: the file is read into memory
      (refused above 1 GiB), only the edited tag is saved
      (`TagExt::save_to` on the `Id3v2Tag`, `FlacFile::save_to` for
      Vorbis comments and pictures), and a FLAC's leading ID3v2 bytes are
      split off before and put back after, verbatim. Then every check
      passed on FLAC (8 KB padding, none, two pictures, 400 KB cover,
      leading ID3v2) and MP3 (ID3v2.3 UTF-16, ID3v2.4 with a NUL list, APE
      and ID3v1 tails): every other entry identical and in order, pictures
      and audio byte-identical, identity unchanged, ID3v2.3 stays 2.3,
      untouched frames and tails byte-identical. lofty may reorder FLAC
      blocks (padding moves) and adds 1 KB of padding where there was
      none; both are valid FLAC.
    - The new bytes are verified (decision 23) before they reach the
      library, then written to a hidden `.cdrack-write-*` file in the same
      folder, fsynced, given the original's permission bits and renamed
      over the original (atomic on one filesystem), and the folder is
      fsynced. A crash leaves the original or the new file, never half of
      either; a stray temporary file is hidden (the walker skips it) and
      removed at the next start with writes enabled. The renamed file is
      a new inode owned by `PUID:PGID` that takes the folder's inherited
      ACL. This amends the invariant "no derived file is created inside a
      library root" to "none is left behind" (the owner agreed,
      2026-11-21).
    - In a FLAC, the Vorbis comments are the file's own tag and win over a
      leading ID3v2 tag, as players read them; edits go to the Vorbis
      comments and the ID3v2 tag stays a read-only fallback, kept byte
      for byte. Phase 1 read the ID3v2 first (changed with the owner's OK,
      2026-11-21; readings change only where the two disagree, in the
      1149 FLACs that carry both, counted by the leftover report; an early
      estimate of 200 came from a partial run).
36. **S4: ReplayGain with symphonia 0.6.1 and ebur128 0.1.11.** Against
    FFmpeg's `ebur128` filter on generated tones, pink noise, a sweep,
    silence with a quiet passage (gating), mono, 24/96, MP3 and AAC:
    integrated loudness within 0.06 LU on every file, album loudness
    within 0.09 LU (FFmpeg prints one decimal), true peak within 0.06 dB.
    On an inter-sample peak (a sine at a quarter of the rate, true peak
    -3.10 dBFS by construction) ebur128 reads -2.99 and FFmpeg -2.50:
    ebur128 is the port of libebur128, which rsgain uses, so values match
    rsgain. Speed on one core of a 2019 laptop CPU, 5-minute tracks: FLAC
    16/44.1 at 414x realtime with true peak (731x without), 24/96 at 197x
    (323x). The library (about 800 hours) is about 2 hours of one core, so
    the job measures true peak. Gain = -18 LUFS minus the integrated
    loudness; album gain over all discs (decision 21) with
    `loudness_global_multiple`, relative gating included. symphonia does
    not decode Opus; the library has none.

Settled 2026-11-21 in phase 2 step 1 (overlay and effective tags):

37. **The overlay and effective tags, as built.**
    - `core::overlay`: 17 editable fields (title, artists, album, album
      artists, track and disc numbers and totals, disc subtitle, date,
      original date, genres, compilation, the four sort names). Each is not
      overridden, set, or cleared. Values are checked on the way in: the
      field's kind, no empty text or list (that is a clear), no zero
      numbers; list entries trimmed and deduplicated. Setting artists or
      album artists also sets the credit string (joined with ", "); a date
      sets the year. Covers join in step 3 with uploads.
    - `overlay::effective(bags, overlay, path)` is the one place a catalog
      track is built: file tags, then the overlay, then a title from the
      file name. The `tracks` tag columns hold the effective values, so
      browse, search and the queue need no change.
    - Storage: `overlays (track_id, field, value jsonb, changeset_id)`, one
      row per edited field, null = cleared, values as plain JSON (`"T"`,
      `["A","B"]`, `7`, `true`). A row that no longer parses is skipped with
      a warning, never fatal.
    - Scans write the file's values; regroup lays the overlays over them
      and rewrites the tag columns of every track with an overlay, plus
      those named in `refresh` (overlay just removed: back to the file).
      `scan::regroup_library` regroups without probing (it walks for cover
      images, takes the library lock, closes it on any outcome).
    - Albums keep their id across a regroup when their grouping key
      changes: a key never seen before takes over the old, no longer keyed
      album whose tracks it holds the most of (ties to the lower id). A
      test fails without it.
    - Bag priority is decided in the model, not by storage order: the
      file's own tag (Vorbis, MP4) first, then ID3v2, APE, ID3v1 (decision
      35). ID3 genre numbers are resolved only when the ID3v2 bag supplies
      the genre.

Settled 2026-11-21 in phase 2 step 2 (changesets):

38. **Changesets, apply, history and revert, as built.**
    - `changesets (library, author, state draft|applied|reverted, reverts,
      note, created_at, applied_at)` and `changes (changeset, track, field,
      edit set|clear|unset, value, before, prior_edit, prior_value)`.
      `core::overlay::FieldEdit` is what a change does to an overlay field;
      unset means back to the file's value.
    - Staging records `before`, the effective value at that moment.
      Staging a field again replaces the change; a change that leaves the
      overlay as it is drops out; a bad value, or a track that is not
      present in the library, stages nothing (all or nothing).
    - Apply runs under the library's scan lock (`scan::edit_library`), in
      one transaction with the regroup: every change is checked against
      its track's effective value now, and any difference (another
      changeset, a retagged file, a missing file) refuses the whole
      changeset and lists the stale changes; restaging takes the new
      value. Then the overlay rows are written with the changeset's id,
      each change keeps the overlay field it replaced, and the library is
      regrouped. While a scan runs, Apply answers busy and changes nothing.
      A cover that fails after the commit is logged and made by the next
      scan.
    - Revert stages a new draft that puts back each replaced overlay field
      (an open revert draft is reused). A field a later changeset changed
      is skipped and named, as is a track whose file is missing, so a
      revert never silently undoes newer work. Applying the revert marks
      the original `reverted`; a revert can itself be reverted. Applied
      changesets are never edited or deleted; drafts can be discarded.
    - Only the library's current owner sees, stages, applies and reverts;
      to anyone else, admins included, a changeset does not exist
      (not found). Tests check the stale refusal and the revert skip fail
      when their guards are removed.
    - The editor and diff pages are step 3; this step is the service and
      its tests.

Settled 2026-11-21 in phase 2 step 3 (the editor):

39. **The editor, as built.**
    - The selection is kept on the server (`selections`, per account, at
      most 5000 tracks) and only ever holds present tracks of libraries the
      account owns. The owner sees Edit album (replaces the selection and
      opens the form) and a Select toggle on album pages and search; select
      mode shows a checkbox on each track row (htmx posts it and swaps the
      selection bar; the page stays), Select disc and Select all tracks.
      Outside select mode the rows look as for anyone (the owner,
      2026-11-22: checkboxes on every row all the time were noise). The
      mode is per browser tab (session storage); without a choice it is on
      while tracks are selected. A sticky bar shows the
      count, Edit and Clear. Readers and admins who do not own the library
      see none of it. "Edits" is in the navigation for owners only
      (`users` session lookup carries `owns_library`).
    - The form (`/edit`) shows each field once: the value every selected
      track shares, or empty with "Several values". An input left as shown
      or emptied changes nothing; Clear and "Back to the file's value" are
      explicit choices per field (the latter only where an edit exists).
      Lists are typed with `;` between entries (artists keep commas and
      slashes). A bad value re-renders the form with the reason and what
      was typed. One selection edits one library.
    - Helpers stage ordinary changes: number tracks in order (per disc,
      play order), titles from file names (only tracks whose file has no
      title tag and no title edit), album artist from track artist (only
      where none). Staging drops a change that sets a value the tags
      already carry, so a review has no "1 to 1" rows; a title shown from
      the file name is not a tag, so filling it is a change.
    - Changes go into the owner's one open draft per library. The review
      (`/changesets/{id}`) groups identical changes (field, before, after)
      with the tracks they are on, each group removable, and says what
      happens to albums: merges, splits, retitles, discs appearing or
      going, from grouping the changed files' neighborhood (their
      grandparent folder, enough for decision 27's sibling joins) before
      and after. A stale Apply answers 409 with each stale change (staged
      against, now) and two choices: keep my changes (restage) or drop
      them. History (`/edits`) lists each owned library's changesets;
      revert stages a draft and says how many changes it left out.
    - Checked in headless Chromium at 360 and 1280 px in both themes: the
      checkbox swaps only the bar, Edit album opens the form, stage,
      review and apply, the refused form, clear; no overflow, no console
      errors, no CSP violations.
    - Covers: the owner uploads an image for the selection (`/edit/cover`,
      the only route with a larger body limit: the scan's 50 MB). It is
      decoded with the scan's limits (12000 px a side), its bytes stored in
      `uploaded_covers` (not derived data, so never in the cache or a
      library folder), its thumbnails made in the cache, and staged as the
      overlay field `cover` (the image's SHA-256; `Track::cover`, never set
      by file tags) on every selected track. An album's cover is then the
      upload most of its tracks carry, ahead of folder images and embedded
      pictures (decision 29); a rescan keeps it. "Back to the files' cover"
      stages unset. Before an album uses an upload, only its uploader (or
      the owner whose overlay names it) can fetch its thumbnails. Writing
      an upload into the files is step 5's.

Settled 2026-11-21 in phase 2 step 4 (issues and missing tracks):

40. **Issues, relink and purge, as built.**
    - The owner's page per library (`/libraries/{id}/issues`, linked from
      Edits): albums with issues, each with Edit (selects the album's
      tracks and opens the form); albums with the same title and artist in
      several folders, with a side-by-side compare (folder, discs, numbers,
      lengths, formats, file names) and "Edit all of these"; the same
      audio at several paths with "Edit these"; missing tracks. Paths are
      shown relative to the library folder. Only the owner gets in; the
      admin's library page keeps its read-only view and points there.
    - Relink (for a re-rip the ladder cannot match, decision 5): the owner
      picks a present file, suggested from the same folder, the same file
      name or the same title (as shown or as the file's tag said), or
      found by searching. Under the library lock, in one transaction with
      the regroup, the missing track takes every file column of the
      file's track (`scan::file_columns`) and keeps its id, edits and
      history; the file's own, newer track is deleted. A file whose track
      has edits or history of its own is refused, so nothing is lost. When
      listens and playlists exist (phase 3), relink must move them too.
    - Purge: only a missing track, only after a ticked confirmation on a
      page that names what goes (its edits and its entries in the edit
      history). The only delete of a track; cascades its overlay, changes
      and selections. Nothing on disk changes.
    - Tests: relink keeps id and edit and plays from the new file, a
      blocked candidate is refused (fails without the guard), purge needs
      the tick and removes the history, a present track is never purged,
      readers and non-owning admins get not found. Checked in headless
      Chromium at 360 and 1280 px in both themes.

Settled 2026-11-21 in phase 2 step 5 (write to files):

41. **Writing to files, as built** (runs and parts: decision 99).
    - Runs only with `CDRACK_ALLOW_FILE_WRITES` and every library folder
      taking a write (a hidden file created and removed each time); the
      page says which is missing. Only the library's owner, FLAC and MP3
      only. Scope: everything pending, a changeset, or an album; the
      preview lists each file and field, and what will be refused, from
      the catalog alone (no file is read).
    - `core::tagwrite`: each field owns the keys `model` reads it from;
      writing drops them all and sets the primary ones (Vorbis: `TITLE`,
      `ARTIST` once per name, `TRACKNUMBER` and `TRACKTOTAL` from the
      effective pair; ID3v2.4: `TPE1` with NUL-separated names, `TRCK`
      `n/total`, `TDRC`). ID3v2.3 stays 2.3 (decision 23): a full date
      becomes `TYER` and `TDAT`, a disc subtitle `TXXX:DISCSUBTITLE`, sort
      names `XSOT`/`XSOP`/`XSOA`, genres one `;`-joined `TCON`; several
      artists or album artists are refused with the reason (2.4 needed).
      The cover writes the front cover picture (FLAC picture block, ID3v2
      `APIC`).
    - `write`: the file is read whole (refused above 1 GiB, or when its
      size or mtime differs from the catalog: scan first), edited in memory
      through lofty's format types (Vorbis comments rebuilt in order, ID3v2
      frames dropped with `retain`: lofty's `remove` reorders both), a
      FLAC's leading ID3v2 tag set aside and put back verbatim, and the
      ID3v2 tag saved alone (`TagExt::save_to`, decision 35). Checked
      before the disk is touched: audio identity, every byte after the tag
      region (FLAC frames; MP3 audio, APE and ID3v1 tails), the FLAC's
      leading tag, every field read back the catalog's way equal to the
      intent (a clear that a leftover tag would undo is refused, naming the
      leftover cleanup), MusicBrainz ids, ReplayGain and lyrics unchanged,
      every entry outside the written keys unchanged and in order, other
      tag blocks and non-front pictures unchanged. Then a hidden
      `.cdrack-write-*` file, fsync, the original's permission bits,
      rename, folder fsync, and a read-back compare.
    - `writeback`: a batch runs under the library's scan lock with its
      regroup. Per file a `write_journal` row (the original tag region,
      size, mtime, tags, the new region's SHA-256) is committed before the
      file is touched; after the write the track row takes the new file
      (the next scan has nothing to do) and the overlay fields the file now
      carries are deleted and kept in the journal. A refused file is
      skipped with its reason; a failed check or a failed replace stops
      the batch (the original is put back when the disk holds neither).
      Undo per batch: only when the file's tag region is still the one the
      write left, the journaled region goes back in front of the rest,
      checked to read exactly the journaled tags, and the cleared overlay
      rows return unless the field was edited since. At start with writes
      on, a pending row (a crash) loses its temporary file and is marked
      written or failed by comparing the file to the expected region.
    - Known: after a write, reverting the changeset that made the edit
      skips its fields (the overlay no longer holds them); undo the write
      first, or edit again.
    - Tests on real bytes (`write_files.rs`) and through the pages
      (`writeback_pg.rs`): undo returns the exact original bytes for FLAC
      and MP3; disabling the check makes the leftover tests fail. Four
      write and undo rounds in headless Chromium left the file's checksum
      unchanged.
    - The leftover tag cleanup (`/libraries/{id}/cleanup`, the owner asked,
      2026-11-21): every FLAC or MP3 with more than its own tag.
      `core::leftovers::cleanup` plans per file from the catalog's tags:
      values only a leftover has are copied into the own tag first (by the
      model's priority: ID3v2, APE, ID3v1); where they disagree the own tag
      wins unless the owner ticks the field ("take the leftover's value",
      for every file where it disagrees); entries no editable field holds
      are named before they go (`TENC`, `COMM`, `MP3GAIN_*`, ReplayGain in
      APE, pictures). An APE tag with `MP3GAIN_UNDO` stays unless its own
      box is ticked. `write::prepare_cleanup` makes the copies through the
      ordinary checked write, then strips a FLAC's leading ID3v2 tag, or an
      MP3's ID3v1 tag and APE tag (found by its `APETAGEX` footer; a tail
      it cannot bound, such as Lyrics3, refuses the file). Checked: same
      identity, the removed blocks gone, the kept blocks as after the
      copies, every field reading as before or as taken. The journal keeps
      the removed tail (`tail_before`, migration 0012), so undo puts the
      exact bytes back; cleanups show in the write history.

Settled 2026-11-21 in phase 2 step 6 (the ReplayGain job):

42. **ReplayGain measuring, as built.**
    - `loudness`: symphonia 0.6.1 (FLAC, MP3, AAC in MP4, Vorbis) decodes
      to f32, ebur128 measures integrated loudness and true peak (S4);
      gain = -18 LUFS minus loudness, none for silence; album loudness
      over all its tracks' measurements (`loudness_global_multiple`, every
      disc, decision 21), album peak the loudest track's. EBU R128's
      relative gate applies to albums too: a track far quieter than the
      rest does not pull the album gain (checked). The EBU Tech 3341 tone
      (1 kHz, -23 dBFS) reads -23.0 LUFS (test). What symphonia cannot
      read is decoded by the image's ffmpeg instead (pipe, `file:` input,
      file-only protocols); found because symphonia refuses a FLAC whose
      STREAMINFO counts the short last block in its minimum block size
      (the test encoder wrote that; the fixtures now follow the spec).
    - `replay_gain` per track (identity measured, track and album gain and
      peak, the album and its track set, algorithm, error), never in the
      files (decision 9) unless written through step 5 later.
    - `jobs`: one album per job; queued after every scan and at start for
      albums with a track unmeasured, measured from other audio, with
      another algorithm, or on a changed album; on demand from the owner's
      issues page (what is missing, or everything again). A track that
      cannot be measured keeps its error and is not retried until its
      audio changes. `CDRACK_JOB_WORKERS` (default 1, `0` off) runners,
      each album on a fresh thread at nice 19; running jobs go back in the
      queue at start.
    - The player (`/api/queue`) gets the file's ReplayGain where it has
      one, else the computed; the owner may prefer computed for a library
      (`libraries.replay_gain_source`). Gain and peak always come from one
      source; a computed album gain only while the track is on the album
      it was measured with.
    - Progress (measured, could not be, albums to go) on the owner's issues
      page and the admin's library page.

Settled 2026-11-21 in phase 2 step 7 (lyrics):

43. **Lyrics, as built.**
    - Sources, first that has text: the owner's text (or none, when the
      owner removed them); synced local lyrics; plain local lyrics;
      LRCLIB's. Local is the embedded tag (`LYRICS`, `USLT`, read as the
      file says) and an `.lrc` file beside the audio with the same name.
      `core::lyrics` parses LRC (several time tags per line, `[offset:]`,
      metadata lines dropped); text without time tags is plain.
    - `.lrc` files: the walker lists them, every scan reads new or changed
      ones (up to 256 KB) into `lyrics` (source `sidecar`, with size and
      mtime) and drops the rows of files that went. The report counts them.
    - LRCLIB: only with `CDRACK_LRCLIB=on` (off by default: it sends the
      artist, title, album and duration out; the deploy guide says so). One
      request a second for present tracks with a title, artist and length
      and no lyrics of their own; a `CDRack/<version>` user agent; answers
      kept, "not found" asked again after 30 days. reqwest with rustls on
      ring and the system certificates (no aws-lc build). Tested against a
      stand-in server.
    - The owner replaces, removes or restores a track's lyrics at
      `/tracks/{id}/lyrics` (linked from the lyrics view); kept in CDRack,
      never written to files. Lyrics are the one change outside the
      drafts (they are additions, decision 9): they apply at once and are
      undone on the same page, which says so (2026-11-29); `.lrc` files
      come from "Write to files" (decision 87).
    - The player: `/api/lyrics/{id}` for readers of the track's library
      (`editable` for its owner). The now-playing panel switches between Up
      next and Lyrics (remembered); synced lines follow playback, the
      current one centered unless the listener scrolled in the last 4 s
      (no smooth scroll under reduced motion), a tap seeks to the line;
      plain lyrics are a static list; the source is named. Checked in
      headless Chromium at 360 and 1280 px in both themes.

Settled 2026-11-22 for phase 3 (step 0, with the owner's answers):

44. **A listen is Last.fm's listen.** The track lasts at least 30 s and was
    heard for half its length or 4 minutes, whichever comes first. Heard
    means played: a seek forward does not count the part skipped. The
    server checks the rule against the catalog's length; the client
    reports how much it heard. So the log, the stats and Last.fm agree.
45. **Listens are idempotent and keep what was played.** Each listen
    carries a client-made id; the server keeps the first one per account
    (the web player retries from local storage; Android, phase 4, sends
    batches after being offline). A listen keeps the title, artists and
    album as the catalog showed them, so stats and Wrapped survive a purge
    or a retag; its track link then goes empty.
46. **A shared playlist shows each person what they may read.** Tracks of
    libraries a viewer cannot read stay in the playlist, hidden for that
    viewer, never removed. A missing track shows greyed; a purged one
    leaves the playlist.
47. **Sharing scopes, locked down by default.** A playlist is private,
    shared with friends, or shared with everyone on this server; at either
    shared scope it is read-only or collaborative (collaborators add,
    remove and reorder; only the owner renames, changes the sharing or
    deletes, decision 15). New playlists are private and read-only; the
    owner opens them up. The stats dashboard uses the same three scopes,
    "just me" by default (decision 14).
48. **Last.fm is the operator's choice, then each person's.** The operator
    creates an API account and sets `CDRACK_LASTFM_KEY` and
    `CDRACK_LASTFM_SECRET`; without them the option does not show. Each
    person connects in Settings through Last.fm's own sign-in, which
    returns to `CDRACK_PUBLIC_URL` (declared, never taken from a request).
    The session key is kept in the database; disconnecting deletes it.
49. **No imports; charts made on the server.** The listen log and the
    playlists start fresh (the owner, 2026-11-22: no Last.fm history, no
    Navidrome playlists). The dashboard's charts are SVG made on the
    server with the design system's tokens; no chart library, nothing new
    for the CSP.

Settled 2026-11-22 in phase 3 step 1 (the listen log):

50. **The listen log, as built.**
    - `core::listen` holds the rule (decision 44). `listens` keeps one row
      per account and client id with the snapshot of decision 45 and a
      scrobble state for step 6; `plays` keeps count and last played per
      account and track, updated by each new listen in the same
      transaction (browse and smart playlists read it, never count).
    - `POST /api/listens` takes `{ "listens": [{ id, track, started_at,
      played_ms }] }` (times in milliseconds since 1970, at most 500): it
      refuses ids that are not UUIDs, tracks the account cannot read,
      implausible times (before 2000 or more than a minute ahead) and
      listens the rule does not allow (checked against the catalog's
      length); it answers accepted, duplicates and each refusal's reason.
    - The web player counts heard time only while playing and only as far
      as the clock allows (a seek forward is not heard), starts a new
      listen when a track starts again from the top, reports once the rule
      is met, and keeps unsent reports in local storage per account until
      the server answers (after a reload, or when back online). Checked in
      headless Chromium: a seek to 20 s of a 32 s track gives no listen;
      17 s from the start gives one.
    - Home's "Jump back in" shows the albums last played that the account
      may still read.

Settled 2026-11-22 in phase 3 step 2 (likes):

51. **Likes, as built.**
    - `likes` holds one row per account and track or album (never both),
      unique per pair; liking twice is liking once. Only what the account
      may read can be liked; a purged track or a regrouped-away album
      takes its likes with it.
    - Hearts on track rows (album, search, Liked), the album header and the
      player bar (`/api/likes`, `/api/likes/track/{id}` for the bar's
      state); every heart for the same item follows a click. A liked heart
      stays visible on its row; the others show on hover with the row's
      actions. Likes are personal: nobody else sees them.
    - The Liked page (`/liked`, in the navigation and linked from home for
      phones): liked albums, then liked songs with play and shuffle.
    - Checked in headless Chromium at 360 and 1280 px in both themes.

Settled 2026-11-22 in phase 3 step 3 (manual playlists):

52. **Manual playlists, as built.**
    - `playlists` (owner, name, description, scope, collaborative, kind,
      rules for step 5) and `playlist_tracks` (position, track, who added
      it); a track may appear more than once, at most 10000 entries;
      positions are renumbered in one statement (uniqueness checked at
      commit). `playlists::access` alone decides who sees and changes a
      playlist (decision 47; the friends scope opens with step 4).
    - One "Add to playlist" dialog (`base.html`, run by `app.js`) for the
      buttons on track rows, the album header (the whole album, in order)
      and the player bar: it lists the playlists the account may add to,
      adds to one, or makes a new one and adds to it (`/api/playlists`).
      Only tracks the account may read are added.
    - The playlist page: a mosaic of up to four album covers, play and
      shuffle (from any row, missing files left out), the rows as on album
      pages, and for those who may edit: a drag handle (browser drag and
      drop, then the page again from the server), up and down buttons
      (plain forms: keyboard and touch), remove. Moves name the entry
      whose place is taken, not an index, so entries hidden from a viewer
      (decision 46) do not shift them. The owner renames, describes and
      deletes (a ticked confirmation).
    - "Playlists" in the navigation and from home; the list page makes a
      new one by name.
    - Checked in headless Chromium at 360 and 1280 px in both themes:
      create from the dialog, add an album, drag, the up button, play from
      a row.

Settled 2026-11-22 in phase 3 step 4 (friends and sharing):

53. **Friends and sharing, as built.**
    - `friendships`: one row per pair (whoever asked first), pending until
      the other accepts; declining, cancelling or ending a friendship
      deletes it. A request goes by account name. There is no directory of
      accounts (it would show every sign-in name to everyone; the other
      person says theirs): this narrows the plan's "list of names when
      sending a request". A request to someone who asked you already makes
      you friends at once. Refusals are named (no such account, yourself,
      already friends, already asked).
    - The Friends page (sidebar, and linked from Settings for phones) with
      requests to answer, friends, and requests waiting; the session lookup
      counts waiting requests for a badge.
    - Playlist sharing (decision 47): the owner picks only you, friends or
      everyone here, and collaborative or not; private is never
      collaborative. `playlists::access` asks `friends::are_friends`, so
      ending a friendship ends the access at once. The Playlists page lists
      "Shared with you"; a collaborative playlist is offered in the add
      dialog with its owner's name, and its rows show who added them. Only
      the owner renames, changes the sharing or deletes.
    - Tested end to end, including that the test fails when the friends
      check is removed; checked in headless Chromium with two accounts.

Settled 2026-11-22 in phase 3 step 5 (smart playlists):

54. **Smart playlists, as built.**
    - Rules (`cdrack_core::smart`, checked there): all or any of items; an
      item is a condition or one level of group with its own all or any.
      Fields: genre, artist, album artist, album, title, year, decade,
      length, format, added, your plays, you last played (or never), you
      liked (a liked album counts for its songs). Sorts: shuffled (a new
      order each day, per playlist), added, most played, recently played,
      longest unplayed, title, artist, year. Limit in songs or minutes
      (minutes rather than the plan's hours; the last song may run over).
      Three starting points offered: most played this year, liked and not
      played in six months, recently added.
    - One compiler (`smart.rs`): every value is a bound parameter; text
      matches literally (`%` and `_` escaped); refused before compiling
      when a value does not fit its field (no control characters in text).
    - Personal to the viewer: their plays, likes and readable libraries,
      so a shared smart playlist shows each person their own result.
      Nobody edits a smart playlist's songs and it is never collaborative;
      only the owner edits the rules. The add dialog does not offer them.
    - At most 1,000 songs, what the play queue takes (`/api/queue/tracks`
      caps there); the order picks which. The playlist page puts the id
      list once on the list (`data-play-list`) and rows carry their
      position (`data-play-from`): rows used to repeat the whole list,
      quadratic in page size, for manual playlists too.
    - Speed: migration 0019 keeps `tracks.genre_keys` (lower case, by a
      trigger: a generated column refuses the array cast) and a covering
      index `tracks_smart` (22 MB at 200k tracks against a 190 MB table).
      Genre rules use array overlap or a joined string; liked uses IN
      lists; the query is ORDER BY with LIMIT (a top-N sort). `perf_pg` at
      200k tracks: smart pages 67 to 91 ms in the sandbox; text rules
      (title, artist, album) read the table and get 150 ms (109 ms
      measured). Indexing text too slowed every other rule more than it
      helped.
    - The editor is a plain form: a select change or add or remove
      redraws it (htmx, or a plain post without JS); typing refreshes only
      the live count and first 20 songs, so focus stays put.

Settled 2026-11-22 in phase 3 step 6 (Last.fm):

55. **Last.fm scrobbling, as built.**
    - Settings (decision 48): `CDRACK_LASTFM_KEY` and `_SECRET` together,
      then `CDRACK_PUBLIC_URL` required (absolute http(s), no query);
      anything else stops the server. `CDRACK_LASTFM_API_URL` and
      `_AUTH_URL` exist for a stand-in only.
    - Connecting: Connect is a link, not a form (the CSP's
      `form-action 'self'` blocks a form redirecting to last.fm; not
      widened), and unboosted (htmx would fetch it and hit
      `connect-src`). It makes a one-use state tied to the account, valid
      ten minutes; the callback takes it once, by the same account, then
      `auth.getSession`. `lastfm_accounts` keeps the name and session key;
      disconnecting deletes the row.
    - What is sent: listens made while connected are `pending` (earlier
      ones stay `none`: no back-fill, so nothing doubles with another
      scrobbler). The listen keeps a track number snapshot (migration
      0020) beside decision 45's. Album artist only when it differs from
      the artist; duration in seconds; the start time as timestamp.
      Disconnecting returns waiting listens to `none`.
    - The sender: the account whose oldest listen has waited longest,
      batches of 50, one request a second at most, woken by a new listen
      or every minute. Older than 14 days (less ten minutes) is
      `too_old`; ignored by Last.fm is `failed` with its reason; no artist
      or title is `failed` without asking. Errors 4, 9, 14, 15 mark the
      connection broken (nothing sent, listens wait, Settings asks to
      connect again); anything else backs off a minute, doubling to six
      hours, shown in Settings. Nothing leaves the log.
    - Now playing: the player posts `/api/now-playing` when a track
      starts, only when connected; the server answers at once and tells
      Last.fm in the background.
    - Signing is Last.fm's MD5 scheme (`md-5`, already in the tree via
      sqlx); reqwest gained its `form` feature.

Settled 2026-11-22 in phase 3 step 7 (the stats dashboard):

56. **The stats dashboard, as built.**
    - `/stats` (yours) and `/stats/{id}` (someone's, when their scope
      allows; otherwise not found, never "forbidden"). Scope in Settings:
      only you (default), friends, everyone with an account here
      (decision 14); the Friends page links a friend's dashboard when it
      opens for friends.
    - Periods: last 7 days, last 4 weeks, last 12 months (whole months),
      each calendar year from the first listen to the last, all time.
      Days and hours fall in `CDRACK_TIMEZONE` (default UTC, checked
      against the database's list at start): one household, one place.
    - Shown: listening time (the hero figure), listens, songs, artists,
      days listened; time per day, month or year (an SVG column chart);
      hours of the week (an SVG heat map); top artists, albums and songs
      by plays or by time; new this period (first heard); albums front to
      back (every present track in order, nothing between). Names come
      from the log's snapshots; links, covers and play buttons only where
      the viewer may read the library.
    - Charts follow the dataviz method: one series in brand color, bars at
      most 24 wide and rounded at the data end, hairline grid, the peak
      labeled, every mark titled (tooltip and accessible name), a table
      under every chart. The heat ramp is one hue, five steps, validated
      in both themes (monotone, 0.06 apart, faintest at 2:1 on the panel).
    - Speed: perf_pg with four people, three years, 219,000 listens read
      raw took seconds for all time, so rollups (the plan's condition):
      migration 0022 keeps, by trigger on every insert, per listen the
      local time, artist, song and album keys and whether it completed an
      album front to back (against the previous listen; late arrivals do
      not re-mark later ones); per person first-heard dates, days, hours
      of the week and all-time totals per artist, album and song. All time
      reads the rollups; shorter periods read the log through a covering
      index. A `CDRACK_TIMEZONE` change rebuilds the local parts once
      (`stats_use_timezone`). Migration 0023 rebuilds a person's rollups
      after any delete of their listens (CDRack deletes none itself).
      The migration's backfill is tested to equal what the triggers make.
      Measured: 7 days and 4 weeks about 10 ms, 12 months and a calendar
      year 86 to 98 ms, all time 41 to 62 ms.
    - `build.rs` reruns the build when `migrations/` changes: `migrate!`
      embeds them, and a new migration alone was silently left out of a
      test build.
    - Recently played (home) reads the newest 2,000 listens instead of
      grouping the whole log (96 ms at 55,000 listens, now 21 ms).

Settled 2026-11-22 for phase 4 (step 0, with the owner's answers and spike
S5 in the sandbox; the phone's half of S5 is pending):

57. **Media3 plays on Android.** ExoPlayer in a `MediaLibraryService`
    (session, notification, lock screen, headset buttons). S5 in the
    sandbox (Media3 1.11.1, Robolectric, which has no real decoders, so
    on PCM): two tracks of one sweep split off-frame play through one
    audio track with no sample lost or added, no lag, no underrun, equal
    to the source within its rounding. Media3's extractors read what
    gapless needs: FLAC has no delay; a real LAME MP3 gives delay 1105
    and its padding; Ogg Opus gives its pre-skip. Media3 fades in the
    first ~23 ms after playback starts (not at track boundaries). With
    float output off, 24-bit audio reaches the device as 16-bit; with it
    on, exact: the app turns float output on. On a Pixel 10
    Pro (Android 17, a spike APK measuring what is written to the audio
    track), round 1: FLAC 16 and 24 bit sample-exact, one audio track
    across the boundary, ReplayGain switching at the exact sample. MP3
    529 samples early on both sides of the boundary: Android's
    `c2.android.mp3` removes its own decoder delay and keeps the length,
    and Media3 removes it again. Opus starts right (pre-skip honored) but
    keeps its end padding, about 14 ms at each boundary, Ogg and WebM
    alike. A change of sample rate opens a new audio track (a short gap
    between albums, never within one). Round 2: MP3 exact once the app
    lowers Media3's delay by the decoder's own 529 samples (and raises
    the padding by as much) when the MP3 decoder is `c2.android.mp3`:
    the phone's output equals ffmpeg's gapless decode, boundary
    included. A queue's last track keeps its end padding (after the
    music). Opus's end padding is 646 to 649 samples here (the last
    packet's samples past the final granule; Media3's Ogg reader does
    not trim it), and Media3 reports the next track one decoder buffer
    late, so a cut of our own at the exact length lost the next track's
    first 649 samples. Round 3 (the last; judged against ffmpeg's decode
    of the same files): FLAC, MP3 and ReplayGain pass at every boundary.
    Opus without help is exactly 646 samples late after the split (the
    padding); with the padding handed to Media3's trimmer the next track
    is exactly 648 samples early. Media3 configures the sink twice for
    the next Opus track, at the exact end of the previous one's output
    and again one decoder buffer (648 samples) later; the trimmer treats
    the second as the end of a stream and drops its held-back tail, which
    by then is the next track's first 648 samples. So step 5 forwards a
    configure for the period already configured, with an equal config,
    no further (the trimmer keeps its state) and confirms Opus on the
    phone; until then Opus is not called gapless on Android. Built in
    step 5 another way (app decision A11): the app's sink holds an Opus
    track's last 120 ms and trims the padding itself at the next track's
    configure, so Media3's trimmer gets no padding and its repeated
    configure is harmless (round 3's run without padding), and the
    padding can arrive late (a stream whose transcode was still running).
    Checked sample by sample under Robolectric; the phone is the owner's.
58. **ReplayGain is applied before the sink, per track, at the sample.**
    Media3 skips custom audio processors when it outputs float, so the
    gain is not a processor: a forwarding sink scales the decoder's
    output and takes each track's gain from the item when it is
    configured (`AudioSinkConfig` names the period). The renderer
    configures it at the exact end of the previous track's output;
    `onProcessedStreamChange`, used in rounds 1 and 2, comes one decoder
    buffer late for Opus (round 2), so it is not used.
    Gain = the track's or album's (modes as decision 34: off, track,
    album, auto), capped by the peak. S5 in the sandbox: the gain changes
    exactly at the first sample of the next track, 16-bit and float, two
    gains in a row included; on the phone (round 3) at the exact first
    sample for FLAC 16 and 24 bit (float) and MP3. The phone keeps its own setting (decision
    10), starting from the account's.
59. **The phone mirrors the catalog it may read.** `cdrack-client` keeps
    albums, artists, tracks, the person's playlists and likes in SQLite,
    updated by delta sync over a server change sequence with tombstones.
    Browsing is local; search asks the server when online (decision 32)
    and the local store offline. Losing a grant removes the library from
    the phone at the next sync, downloads included.
60. **`/api/v1` is the phone's contract.** Request and answer types live
    in `cdrack-core::api` (serde), shared by the server and
    `cdrack-client`; `docs/api-v1.md` describes them. `v1` only grows by
    new fields, and unknown fields are ignored. The web player's `/api/*`
    stays internal.
61. **Devices and pairing** (decision 16 made concrete). The phone asks
    for a code and shows it (and its QR); the person approves it under
    Settings, Devices on the web; the phone, polling, gets a token. Codes
    last 10 minutes, are single use and throttled. The server keeps only
    a token hash; devices are listed with last use, renamable, revocable
    at once; disabling an account or resetting its passphrase ends its
    devices. Requests use `Authorization: Bearer`; cookies do not work
    on `v1`, and the Origin check of decision 30 does not apply to it.
    On the phone the token is encrypted with an Android Keystore key.
62. **Rust does the bookkeeping, Kotlin the device.** `cdrack-client`:
    store, sync, the listen queue, downloads (plan, fetch with resume,
    verify, delete), tested against a real server. Kotlin: playback, UI,
    scheduling (WorkManager calls into Rust). rustls with the system's
    and user-added CAs.
63. **Downloads are whole, checked files**, original quality by default
    (the owner, 2026-11-22), or Opus 160 or MP3 320 per person; length
    and SHA-256 with every file; transcodes finished before they are
    sent. App-private storage. Downloaded albums and playlists follow the
    server. Wi-Fi only unless mobile data is allowed.
64. **Transcodes the phone can play gaplessly and seek.** Found by S5:
    the server's transcodes are written to a pipe, so ffmpeg cannot go
    back to finish them. The MP3 has no LAME gapless header (delay and
    padding read as 0: about 25 ms of silence at the start and the
    padding at the end of every track, the web player's MP3 quality
    included), and the WebM Opus has no duration and no cues (not
    seekable). Phase 4 step 2 writes transcodes to a seekable file
    instead; the Opus container for the phone is chosen with the phone's
    S5 results. Built in step 2 (decision 72): Ogg for everyone.
65. **The stream cache is separate** (Media3's cache, 2 GB by default,
    least recently used out; downloads never evicted), and the next
    track is fetched ahead.
66. **Quality follows the network**: Wi-Fi and mobile settings (metered
    Wi-Fi counts as mobile), original on Wi-Fi and Opus 160 on mobile by
    default; downloads always play from the download; offline mode shows
    and plays only what is on the phone.
67. **Offline listens**: the rule of decision 44 through `cdrack-ffi`,
    queued in SQLite with their ids, sent in batches of up to 500
    (decision 50); Last.fm takes them up to 14 days old (decision 55).
68. **The app follows the web's design**: CDRack tokens, dark first, the
    album accent from the server (decision 17), not dynamic color;
    TalkBack labels, touch targets, font scaling.
69. **Android 15 and later** (minSdk 35, the owner's usual target);
    installed and updated with Obtainium from the signed APK on each
    release; F-Droid possible later.
70. **Where the server is.** The phone talks to the address it was
    paired with, public or private over a VPN such as NetBird (the
    owner's case); the code is the same. An unreachable server puts the
    app in offline mode until it answers again. Plain `http` only for a
    local network address, chosen when pairing.

Settled 2026-11-23 in phase 4 step 1 (devices and pairing):

71. **Devices and pairing, as built** (decision 61).
    - `POST /api/v1/pairings` (a device name) gives a code `XXXX-XXXX`
      (8 of 31 characters without look-alikes, about 40 bits), a poll
      secret and `approve_path` (`/settings/devices?code=`, which only
      fills the field in, for a QR code). Codes last 10 minutes; at most
      10 asked per client address per 15 minutes (`client_addr`, so
      `CDRACK_BEHIND_PROXY` applies). Expired pairings are deleted when
      the next is made.
    - Settings, Devices: the person types the code, sees the device's
      name and approves it under a name or refuses. The answer form
      carries the code again, never a row id, so only someone who saw the
      code can answer. Wrong codes count against the account (10) and
      the address (20) per 15 minutes, the login budgets; past them a
      right code waits too.
    - `POST /api/v1/pairings/poll`: waiting, approved (the token and who
      it is, once: the device row is made at that moment), refused, or
      expired (also for an unknown, malformed or already collected
      secret). After a final answer the pairing is gone. An approval
      whose account was disabled before collection is expired.
    - Tokens: 256 random bits, base64url, stored as SHA-256 only, no
      expiry. `Authorization: Bearer` on `/api/v1`; cookies are never
      read there and the pages' Origin check does not apply (its own
      router, `no-store`, JSON refusals with a stable `error` code, 401
      with `www-authenticate: Bearer`). The account must be enabled on
      every request; `last_used_at` is written at most once a minute.
    - Revoking deletes the device (the plan's `revoked` column was not
      needed); the next request is refused. The phone can unpair itself
      (`POST /api/v1/me/unpair`). Disabling an account or an admin's
      passphrase reset deletes its devices and its approved, uncollected
      pairings; a person changing their own passphrase keeps theirs
      (listed, removable).
    - `cdrack_core::api` holds the first types (`PairingStarted`,
      `PollAnswer`, `Me`, `ApiError`), never `deny_unknown_fields`;
      `docs/api-v1.md` describes them.
    - Tests (`devices_pg.rs`): the whole flow, a code typed in any case
      and spacing, collection once, expiry before and after approval,
      refusal, other accounts kept out, rename, revocation on the next
      request, unpair, reset and disable, cookies refused, both
      throttles; removing the collection delete or the wrong-code count
      makes them fail. Checked in headless Chromium at 360 and 1280 px in
      both themes.

Settled 2026-11-23 in phase 4 step 2 (sync, streams and downloads):

72. **The phone's side of the server, as built** (decisions 59 to 66).
    - Sync (migration 0025, `sync.rs`): views build each album's and
      track's payload (effective tags, artists, discs, cover and accent,
      stream facts, size, audio identity, missing, effective ReplayGain;
      nulls left out). `sync_rows` keeps per row the payload as sent, its
      MD5 and the change number (`sync_seq`) it last changed at; a gone
      row keeps a tombstone. Statement triggers with transition tables
      mark a library dirty on any write to tracks, albums, their artists
      and discs, computed ReplayGain, artist names, or the library's name
      and ReplayGain source. A refresh clears the mark in a short
      transaction (a writer in flight on an already dirty library is
      waited for: a row whose committed state is clean is not, its mark
      lands at commit), then recomputes the library under an advisory
      lock and numbers only rows whose payload changed: a rescan that
      changes nothing changes nothing. It runs every 5 s in the
      background and before each sync answer (giving up after 200 ms, so
      a scan in progress never holds a phone).
    - `GET /api/v1/sync?cursor=`: per library its own last number in the
      cursor (`1:5821,3:40`), libraries in id order, up to 1000 changes a
      page with the stored payloads passed through unparsed. A library
      granted later arrives whole; a revoked one leaves the list and the
      cursor (the phone drops it). Playlists (every one the account sees,
      with a version over what this viewer sees, decision 46) and a likes
      version come on every page; changes there are fetched by id.
    - Measured (`perf_pg`, release, 200,000 tracks): first sync 221 pages,
      the slowest 39 ms, 130 MB, 6 s in all; after one album's edit one
      page of 11 changes (6 KB, 10 ms). Recomputing costs about 0.1 ms a
      row in the background (25 s at 200,000 tracks, 1 to 2 s for the
      typical household's 10,000): a scan or an edit regroups the whole library and
      rewrites every artist link, so every payload is rebuilt to find the
      few that changed. Pages first built payloads per request (159 ms);
      storing them fixed it.
    - `v1` calls with the web's rules: playlists (fetch, create, add,
      remove, move by entry; `playlists::access`), likes, search (ids),
      lyrics, listens (source `android`), now playing, covers, streams
      (ranges, never compressed) and `file`: waits up to two minutes for a
      finished transcode, then its length and SHA-256 (hashed in chunks),
      and for Ogg Opus its exact length and end padding read from the
      packets (`transcode::ogg_opus_facts`, the spike's method).
    - Transcodes (decision 64): MP3 and Opus are written by ffmpeg to the
      cache's `.part` file itself, not a pipe; listeners follow its size.
      MP3s now carry the LAME header with delay and padding (the web
      player's MP3 quality gains), checked by `stream_pg`. Opus is Ogg for
      everyone (the web's element engine plays it; WebM had no duration
      or cues); a listener who streams a file still being made gets the
      provisional header. Old WebM files in a cache simply age out.
    - Tests (`sync_pg.rs`): first sync whole and paged, nothing after a
      quiet rescan, an owner's edit as one change, computed ReplayGain,
      missing then purged (a tombstone; removing the tombstone step makes
      it fail), grants and revocation, a shared playlist's hidden entry
      never sent, versions, likes, search, listens, lyrics, the original's
      hash and ranges, the Opus file's facts, the refresh's waiting and
      stepping aside. Every page parses as `cdrack_core::api::SyncPage`.

Settled 2026-11-23 in phase 4 step 3 (`cdrack-client` and `cdrack-ffi`):

73. **The phone's Rust half, as built** (decisions 59, 62, 63 and 67).
    - Store: SQLite through rusqlite 0.32 (bundled; its libsqlite3-sys is
      the one sqlx already links in this workspace, and only one crate may
      link SQLite), WAL, migrations by `user_version` (a store from a newer
      app is refused, never altered). Albums and tracks keep the server's
      payload whole (`data`) beside the columns browsing sorts and searches
      by; artists and their album and track links; playlists with the
      version whose entries are stored; likes; the listen queue; download
      targets and files. One connection behind a mutex; the lock is never
      held across an await nor taken twice (a nested take hung the first
      test run).
    - Sync: pages applied one transaction each with the cursor, so an
      interrupted sync resumes; a library no longer listed goes with its
      albums, tracks, orphaned artists and files; playlists whose version
      moved are fetched, ones no longer shared dropped with their download
      target; likes fetched when their version moved. A like set from the
      phone goes to the server first, then the store.
    - Listens: the rule (`cdrack_core::listen`) against the stored length;
      queued with a UUID; sent oldest first in batches of 500; whatever the
      server answered for leaves the queue (accepted, duplicate, or refused
      for good); offline or unpaired, everything stays.
    - Downloads: targets are an album, a playlist or the liked songs (liked
      albums' tracks included) at a quality; a track wanted twice is
      fetched once at the best quality asked (original, then Opus, then
      MP3). One file per `download_next` (WorkManager loops it): the
      server's `file` facts, a `.part` resumed with a range when it is from
      the same file (same SHA-256 as when it started), the length and hash
      checked before the rename; a part that fails the check is deleted.
      Network trouble does not count as an attempt; other failures count,
      and a track stops after 3 until `retry_failed`. A cap (bytes) stops
      new files and never deletes. `prune` (after every sync and every
      `forget`) deletes what nothing wants. Opus files keep their exact
      length and padding for the player (decision 57).
    - Browsing reads the store: albums by added, title, artist or year;
      album, track, artist pages; playlists; liked songs and albums;
      offline search (every folded word as a literal substring, prefix
      matches first) and the server's search as ids.
    - HTTP: reqwest 0.13 with rustls on ring, certificates through
      rustls-platform-verifier (Android's store, user-added CAs included);
      on Android the app calls `Tls.init(context)` once and ships the
      verifier's Android classes. 401 is always `Unauthorized` (pair
      again); no answer is `Offline`.
    - FFI: one `CdrackClient` object (store reads plain, network calls
      `suspend`), pairing as free functions, flat errors by kind. Built
      for arm64-v8a and x86_64 with cargo-ndk and NDK r27d (about 6.5 MB
      each, 38 exported functions and `Tls.init`); CI builds them.
    - Tests (`client_pg.rs`, the real server on a socket): pairing,
      first and quiet syncs, browsing, accent-blind search with `%`
      literal, likes, a shared playlist arriving in order and leaving when
      unshared, listens queued offline out of order and sent, a revoked
      token (calls fail, listens stay), downloads one by one, a resumed
      half file, a corrupted part (fails once, then whole), forget, the
      cap, Opus padding, best quality wins, a grant removed mid-download
      (the fetch fails, the sync removes the library and every file).
      `flacenc` builds optimized in debug (`profile.dev.package`): the
      40-second test tracks took minutes to encode without it.

Settled 2026-11-24 for phase 5 (step 0, with the owner's answers):

74. **A Wrapped is a person's calendar year**, in `CDRACK_TIMEZONE` as the
    dashboard's years (decision 56). It opens on 1 December, counting 1
    January to today, and keeps updating through 31 December; past years
    stay. Computed on request from the log and the rollups, never stored
    (a late phone batch or a purge shows at once; no second copy of
    anyone's listening). Names from the log's snapshots (decision 45);
    links, covers and play buttons only where the viewer may read the
    library. Fewer than 50 listens or less than 3 hours in the year:
    "not enough listening yet".
75. **The cards**, in order, each skipped when its data is too thin:
    listening time (hero, with listens and days); top artist (hours,
    share, their most played song); top 5 artists, songs (by plays) and
    albums; top genres by time (the catalog's, of linked tracks); new
    this year (artists first heard); when you listen (hours of the day as
    a clock chart and a pattern name: early bird, daytime, evening, night
    owl); biggest day, longest streak, the song on repeat (most plays in
    one day); albums front to back (decision 56's rule); web against
    phone; compared to last year; Together (decision 78); the summary
    with "Save as playlist". Charts as the dashboard's (SVG on the
    server, dataviz method, decision 49); colors from the top albums'
    accents (decision 17), contrast checked in both themes.
76. **Who sees a Wrapped:** its owner always; others when the owner's
    stats scope lets them see the dashboard (decision 47), otherwise not
    found. No new setting.
77. **One contract, two renderers.** `cdrack-core::api::Wrapped`: the
    web's templates render it at `/wrapped/{year}` (full-screen cards:
    tap or click halves, swipe, arrow keys, a progress bar; the plain
    page at `?all` and without JavaScript); `/api/v1/wrapped/{year}`
    serves it to the phone, which draws the cards in Compose (no web
    view). Motion: a short slide and counting figures, a plain cut and
    final figures under reduced motion; every card readable by a screen
    reader. Home (web and app) shows a banner while a year is open, until
    the end of January.
78. **Together**, the household card: the total time of the viewer and
    the friends whose stats scope lets the viewer see them, the artist
    all of them played most, and the listening twin (the friend whose top
    artists overlap the viewer's most). Nobody outside those scopes is
    counted; with no such friend the card is skipped.
79. **A summary image you share yourself.** The summary card as a PNG,
    rendered on the server from its SVG with `resvg` (pure Rust): a
    download on the web, the share sheet on the phone. Nothing is
    published (decision 14); the person decides where it goes. It shows
    only that person's own figures, never Together's.
80. **"Save as playlist"** makes a private manual playlist "Top songs
    {year}" from the year's top songs, once; pressing again opens it.
    Never made automatically.

Settled 2026-11-24 in phase 5 step 1 (the numbers):

81. **Wrapped's numbers, as built.**
    - `wrapped::wrapped(pool, viewer, viewer_libs, owner, year, tz)`:
      `Ready(api::Wrapped)`, `NotEnough` (below 50 listens or 3 hours),
      `NotYet` (the current year before 1 December) or `NotFound` (scope,
      a future year, no account). `wrapped::years` lists the open years
      that pass the minimum (from the day rollups, one query).
    - Artists and albums ranked by time heard, songs by plays (5 each);
      the top artist carries its most played song. Genres from the
      catalog's `tracks.genres` of linked listens, case folded, a song's
      time split evenly between its genres. New artists from
      `listen_firsts`. Hours, streak (longest run of local days, the
      latest on a tie), biggest day and totals from `stats_days` and the
      log; the song on repeat needs 3 plays in one local day; front to
      back from `album_done` (decision 56). Accents from the top albums'
      covers the viewer may read. The pattern: the part of the day with
      the most time (early bird 5 to 11, daytime 11 to 17, evening 17 to
      22, night owl 22 to 5), a tie to the earlier part.
    - Every query bounds the year with `make_timestamptz(year, 1, 1, 0,
      0, 0, tz)`, so the year's edge follows `CDRACK_TIMEZONE` (tested
      with Europe/Amsterdam at 23:30 and 00:30 around New Year).
    - Speed: on `perf_pg` (four people, three years, 219,000 listens)
      156 to 168 ms per person-year, the queries side by side; no
      rollup per year needed.

Settled 2026-11-24 in phase 5 step 2 (the web story):

82. **Wrapped on the web, as built.**
    - `/wrapped` (the latest open year, or a note on when one opens),
      `/wrapped/{year}` (yours), `/wrapped/{year}/{id}` (someone's, by
      their stats scope, else not found), `POST /wrapped/{year}/playlist`
      (yours, an open year). Not enough and not yet are notes, not errors.
    - One page of cards (`wrapped.html`): without JavaScript and at
      `?all` they stack as the plain page. `app.js` makes the story: one
      card at a time over the whole window, a progress bar, previous,
      next and close buttons (in the markup, hidden until then), tap the
      left third or the rest, swipe, arrow keys, space (not on a focused
      button), Escape or close to the plain page in place. Focus moves to
      each card's heading; cards are "n of m"; the shell behind is inert.
      Figures count up, the cards slide; under reduced motion neither.
      `.page`'s entrance animation is off while the story is open: its
      filled translate made `main` the box a fixed element sits in.
    - Cards in decision 75's order, each skipped when empty; accents
      cycle through the top albums' (data-accent, applied by app.js under
      the CSP). Dates read the American way ("Tuesday, June 10"); hours
      24-hour as everywhere else.
    - Charts: the clock (24 wedges from an inner ring, labels outside the
      longest, SVG titles, a table); genres as a meter list (`<meter>`,
      track a lighter step of the brand); web against phone as a thin
      segmented bar with a 2px surface gap and a legend with shares. The
      two categories are new tokens `--chart-web` (the reference
      palette's blue) and `--chart-phone` (the brand, a step darker in
      dark mode to stay in the lightness band), validated in both themes
      on `--surface` with the dataviz script.
    - "Save as playlist": "Top songs {year}", the year's 50 most played
      songs the person may still play, kept in `wrapped_playlists`
      (migration 0026); the button then opens it; deleting the playlist
      lets the button make a new one. Two presses at once keep one.
    - Home shows a banner while a year is announced (`wrapped::banner`:
      December this year's, January last year's, when open and above the
      minimum); the stats page links every open year.
    - Checked in headless Chromium at 360 and 1280 px in both themes:
      every card shown alone, focus, no overflow, Tab never reaches the
      shell, tap, swipe, Escape, reduced motion, saving; no console
      errors or CSP violations.

Settled 2026-11-24 in phase 5 step 3 (Together and the image):

83. **Together and the summary image, as built.**
    - `wrapped::together(pool, viewer, year, tz)`, on the viewer's own
      Wrapped only (`api::Wrapped::together`, `#[serde(default)]`):
      accepted friends whose `stats_scope` is friends or everyone, not
      disabled, with listening that year; nobody else is read (not
      someone with scope everyone who is no friend). Total time includes
      the viewer's; the shared artist is the one every one of them
      played, most combined time; the twin has the most of the viewer's
      top 20 artists (by time) among their own top 20, a tie to more
      time on those, up to three named in the viewer's order. Names from
      the viewer's rollup labels. The card says it counts only friends
      who share their stats.
    - The image: `wrapped_image::summary_svg` lays out the summary at
      1080 by 1350 (4:5) and `summary_png` rasterizes it with resvg 0.50
      (`text` only: no system fonts, no memory-mapped fonts, no raster
      decoders), fonts embedded from `crates/server/assets/fonts`
      (DejaVu Sans and Bold, the Bitstream Vera license beside them as
      `LICENSE-DejaVu.txt`). Contents: the year, the owner's name, the
      minutes, top 5 artists and songs (cut to 20 characters with an
      ellipsis), listens, days, time, the top genre, "CDRack". No server
      address, no covers, nothing of Together's. Text is XML-escaped.
      The background mixes the top album's accent into the dark canvas
      only as far as keeps both text colors at 4.5:1 or better (tested
      with yellow, white, gray, dark blue). Scripts DejaVu lacks (CJK)
      show as empty boxes.
    - `GET /wrapped/{year}/summary.png`: your own open year only,
      `attachment`, `private, no-store`, rendered off the async threads.
      130 to 180 ms per request in a release build (the Wrapped
      included). The summary card links it with `download` and
      `hx-boost="false"`.

Settled 2026-11-24 in phase 5 step 4 (the phone):

84. **Wrapped in `/api/v1` and the client, as built.**
    - `GET /api/v1/wrapped` (`WrappedYears`: open years and `announce`,
      the year home shows now, from `wrapped::banner`), `GET
      /api/v1/wrapped/{year}` (`api::Wrapped`; 404 `not_enough` or
      `not_yet` with the web's sentence, shared as
      `wrapped::not_enough_text` and `not_yet_text`, or `not_found`),
      `GET /api/v1/wrapped/{year}/summary.png` (with the media routes: not
      compressed, `private, no-store`), `POST /api/v1/wrapped/{year}/playlist`
      (`WrappedSaved`). The account's own year only; `docs/api-v1.md`.
    - `cdrack-client::wrapped`: `wrapped_years`, `wrapped` (a
      `WrappedAnswer`: ready, or the note), `wrapped_image` (to a path the
      app gives), `save_wrapped_playlist` (then the sync every playlist
      change does). Nothing is stored. The FFI mirrors the contract as
      records (a macro for the flat ones) and `WrappedAnswer` as an enum.
    - Tested end to end in `client_pg.rs` (open years, a year, the notes,
      a future year, the image, saving twice and the store following).

Settled 2026-11-25 (the owner's asks, with the owner's answers):

85. **The uploaded cover as the folder's cover file.** "Write to files"
    also saves a cover written to songs as `cover.jpg` or `cover.png` (by
    the image's bytes; anything else is not written) in each folder
    holding those songs (`cover_files.rs`): every disc folder of an album
    gets one. A cover file of the same type keeps its name (`Cover.JPG`
    stays); cover files of the other type are removed, so one remains.
    Only plain files: a link or a folder named like a cover stops that
    folder. A folder whose songs were given different covers gets none.
    Each change is journaled first (`write_files`, migration 0027: the
    bytes before, none when there was no file, and a hash of what was
    written), made through a hidden file renamed into place (the song's
    permission bits), read back. Undo, with the songs, restores or
    removes it, refusing a cover file changed since; a crash is settled at
    the next start. Only when the batch was not stopped. The scanner
    already prefers `cover.*` as an album's art.
86. **The lyrics lookups page** (`/admin/lyrics`, admins only: it lists
    every library): on or off and the address, the last answer and the
    last error (kept in memory, cleared by a restart), how many songs are
    waiting, found synced, found plain and not found yet (asked again
    after 30 days), the next ten in the queue, and the 50 latest answers
    with their time and result (migration 0028 indexes them). Each answer
    is also one log line with the track's id only.
87. **Lyrics as `.lrc` files** (the owner's ask, the recommended form): a
    "Save lyrics as .lrc files" button on the write page
    (`lyric_files.rs`, `POST /libraries/{id}/write/lyrics`) writes the
    lyrics a song shows from CDRack only: LRCLIB's when the song has no
    lyrics of its own, or the owner's own text (which may replace an
    `.lrc` holding something else). Named as the song with `.lrc`, UTF-8,
    ending in a newline; synced lyrics keep their timings, plain ones are
    plain lines (read back as plain). Not embedded in the tags: synced
    lyrics in tags are poorly supported elsewhere. Journaled in
    `write_files` like the cover files (Undo, recovery), the song's
    permission bits; the catalog follows at once (the sidecar row a scan
    would make, so the next scan has nothing to reread). The write
    history counts these files with the songs.
88. **Public on GitHub, AGPL** (the owner, 2026-11-25).
    - License: AGPL-3.0-or-later for the server, the core, the client
      and the app (one license for everything the APK carries). Every
      dependency checked compatible (MIT, Apache-2.0, MPL-2.0, LGPL-3.0,
      BSD, ISC, Unicode, CDLA-Permissive-2.0). Settings, About shows the
      version, the license and a link to `web::SOURCE_URL` (section 13:
      a fork that changes the code points it at its own source).
    - Wording: no other product is named in the repo's own text; CDRack
      is described on its own terms.
    - CI and releases on GitHub (`.github/workflows`; Gitea's workflow is
      gone), images on `ghcr.io/xblackbytesx/cdrack-server`.
    - README pictures come from a demo library (`demo/`): facts from
      MusicBrainz (`fetch_metadata.py` turns `wishlist.json` into the
      committed `library.json`), silent FLACs with real tags and lengths
      (`build_library.py`, plain Python, a unique sample count per file
      because identity is the audio), covers from the Cover Art Archive
      cached in `demo/.cache` and never committed. `screenshots.py` seeds
      an account through the server's own API from `plan.json` (only the
      albums' added dates are set in the database, so the order holds),
      takes the web shots, exports the home the phone shows, and
      `hero.html` draws the laptop and phone (no product photos or logos)
      around the web home and the app's own home (`ShowcaseTest`).
      `make screenshots` runs it all in Docker
      (`docker/docker-compose-screenshots.yml`).
    - 2026-12-08 (the owner: a README that sells it, recommendations and
      Wrapped in the pictures, dark first): `library.json` keeps the
      credited artists' MBIDs, written as `MUSICBRAINZ_ARTISTID` and
      `MUSICBRAINZ_ALBUMARTISTID`, so the demo's artists match by their
      files. `fetch_similar.py` (by hand) asks ListenBrainz what the
      server would and commits `similar.json`; `screenshots.py` loads it
      into `similar_artists` and `similar_fetched` before the overview
      page matches the artists, so the switches stay off and nothing
      leaves the machine. The seeded history reaches back to January 1
      of the latest open Wrapped year. New shots, dark only:
      `recommendations-dark.png` (Home at the first shelf, the outside
      row on) and `wrapped-dark.png` (the story's first card). The README
      shows six dark shots and links the rest
      (`docs/screenshots/README.md`); the finished phase plans moved to
      `docs/plans/`; `deploy/` has a second example without a reverse
      proxy (`docker-compose.no-proxy.yml`, a host port, both proxy
      switches off) and the Traefik example sets no middlewares of its
      own; `CONTRIBUTING.md` covers running, checking and the house rules.
    - 2026-12-09: the export also pairs a throwaway phone with the demo
      server and records its answers (`out/phone/api.json`); the app's
      `ShowcaseTest` replays them to the real client for its album, now
      playing, recommendations and Wrapped pictures (app A29). Every
      album's cover is exported.

Settled 2026-11-28 with the owner (the editing tools felt scattered; a
manual lyrics trigger, also from the phone):

89. **Lyrics looked up by hand** (amends 11, 43 and 86).
    - Who: the library's owner or an admin (the owner's pick), on the web
      and the phone, only with `CDRACK_LRCLIB=on`. Typing, removing and
      restoring lyrics stays the owner's (decision 6).
    - What a song shows, first that has text: the owner's text; synced
      local lyrics; synced LRCLIB lyrics; plain local lyrics; plain LRCLIB
      lyrics. Synced beats plain, so asking for synced lyrics for a song
      with plain ones of its own works without touching the owner's slot.
      The job still asks only about songs without lyrics of their own;
      LRCLIB's synced lyrics reach a song with plain ones only when
      someone asked.
    - A lookup (`lyrics::lookup_track`): LRCLIB's exact `/api/get`, then
      `/api/search` (title and artist) unless the exact answer is synced.
      Best: synced before plain, the exact answer, the same album, the
      closest length; a search hit more than 3 s off the song is listed
      but never taken. Instrumental records are skipped.
    - Keep the better copy: an answer never replaces lyrics with nothing,
      nor synced with plain ("Nothing better at LRCLIB; the lyrics found
      before stay"), except when someone picks a match on the song's page
      (`POST /tracks/{id}/lyrics/use`, fetched by id). "Remove LRCLIB's
      lyrics" clears the row with `retry_after = infinity`: the job never
      asks again, a lookup by hand still may. Nothing found for a song
      with lyrics of its own is also `infinity`.
    - One `lyrics::Lrclib` per server (`AppState.lrclib`): one request at a
      time, a second apart, shared by the job and the lookups; a `Notify`
      wakes the job when songs are queued.
    - In bulk, from the Lyrics tab: "Ask LRCLIB again about the N not
      found" and "Look for synced lyrics for N songs" (plain, not the
      owner's) set `retry_after = now()`; the job's queue (`WANTED`) takes
      any LRCLIB row that is due, and songs never asked that have no
      lyrics of their own.
    - Where: the player's lyrics panel ("Find lyrics", "Find synced
      lyrics"; `POST /api/lyrics/{id}/lookup`, the answer re-renders the
      panel with one sentence), the song's page (`/tracks/{id}/lyrics`:
      what it shows, the lookup with LRCLIB's other matches, the owner's
      text), each row of the Lyrics tab (back to the tab, naming the
      song), and the phone (`POST /api/v1/lyrics/{id}/lookup`,
      `can_look_up` on `GET`; app A30).
    - `.lrc` files (decision 87): LRCLIB's synced lyrics shown over plain
      ones of the song's own are saved too, replacing a plain `.lrc`.
    - Tests (`lyrics_pg.rs`, against the stand-in with search and by-id
      routes): the search's synced hit beats the file's plain lyrics, a
      240 s hit is never taken, picking and forgetting, the kept copy,
      the tab's redirect and bulk queue, readers refused, an admin who
      does not own the library looks up but cannot type, the phone's flag,
      403 and 409, and the `.lrc` of LRCLIB's synced lyrics.
90. **Manage: one place per library** (replaces `/edits` as the owner's
    start; amends 39 to 42).
    - Navigation "Manage" (owners only, `/manage`): the owner's libraries,
      or straight to the only one. `/edits` redirects there.
    - Each library (`/libraries/{id}`) has one tab bar (`_manage.html`) on
      every tab: Overview, Edits (`/libraries/{id}/edits`: the draft and
      the history), Issues (as before, without ReplayGain), Lyrics
      (`/libraries/{id}/lyrics`: counts, songs without, plain or synced
      lyrics, 50 a page, each with its state and "Look up now"),
      ReplayGain (`/libraries/{id}/replaygain`: progress, measure, which
      ReplayGain plays), Files (`/libraries/{id}/write`: tags, cover
      files, `.lrc` files, the leftover cleanup, the write history with
      Undo). The rule: everything that touches the files is on Files;
      everything CDRack adds by itself has its own tab.
    - Overview, in the order work is done: 1 Edit in CDRack (the open
      draft with "Review and apply", or how to start), 2 Write to files,
      optional (files and lyrics living only in CDRack, or "off on this
      server"); then what the scans found and what CDRack added
      (ReplayGain and lyrics counts). It never probes the library folders
      (the Files tab does, decision 41).
    - Detail pages keep a breadcrumb to their tab (a changeset to Edits,
      compare and missing to Issues, the cleanup to Files). The admin's
      `/admin/lyrics` stays: the server-wide job for admins.
    - htmx no longer settles `style` (`attributesToSettle` in
      `base.html`): templates carry no inline styles, and settling copied
      an empty `style` between same-id elements across a swap (the song's
      lyrics page posting to itself), which the CSP blocked.
    - Checked in headless Chromium at 360 and 1280 px in both themes on
      the demo library with an LRCLIB stand-in: every tab, a lookup and a
      picked match on a song's page, a lookup from a tab row, the
      player's "Find lyrics"; no overflow, no script errors, no CSP
      violations.

Settled 2026-11-29 for phase 6 (`docs/plans/phase-6.md`: artist matching
with MusicBrainz first, then recommendations):

91. **The greeting on home is optional** (phase 6 step 0). A per-person
    setting, `users.hide_greeting` (migration 0029, off: greeted), a
    "Greet me on Home (web and phone)" box in Settings, Look (saved with
    the theme). Off, home starts at its shelves on the web; the phone
    hides "Welcome back" and "Hi, name" but keeps the counts and sync
    status (app A31). `api::Me.hide_greeting` carries it to the phone.
    Tests: the box's round trip and home with and without (`web_pg`),
    the phone's flag (`devices_pg`).

92. **MusicBrainz artist ids are editable fields** (phase 6 step 1, the
    owner, 2026-11-29). `artist_ids` and `album_artist_ids` (lists, in the
    order of the names, lowercase UUIDs, checked) join the overlay, so an
    id is an edit like any other: staged, reviewed, applied, revertible,
    written by "Write to files". Keys: Vorbis `MUSICBRAINZ_ARTISTID` and
    `MUSICBRAINZ_ALBUMARTISTID`, one entry per id; ID3v2 `TXXX:MusicBrainz
    Artist Id` and `TXXX:MusicBrainz Album Artist Id`, as Picard writes
    them: NUL-separated in ID3v2.4, `/`-joined in ID3v2.3 (the model reads
    all three). The write check now compares MusicBrainz ids with the
    intent (decision 41: only written id fields may change). Not in the
    edit form; the review shows them as "MusicBrainz artist ids".
93. **A match is certain** when the name matches exactly one MusicBrainz
    artist (folded, or an alias) and at least one of our albums by that
    artist is among its release groups (titles folded, a trailing
    `(...)` or `[...]` ignored); or when the files carry the id
    (`artists.mbid`, state `files`). Otherwise the owner reviews the
    candidates (up to ten; the first three have their release groups
    checked, best first: exact name, then most albums in common), or it
    is `not_found`.
94. **Ids reach the tracks only through the owner's draft.** Matches live
    in `artist_matches` (migration 0030; states waiting, files, certain,
    review, owner, none, not_found). "Stage the ids" (`musicbrainz::stage`)
    puts each present track's id lists into the owner's open draft when
    every name on it has an id and the track's own names are exactly the
    credited ones (folded); a list the track carries already drops out.
    The owner applies as usual; writing to files stays a separate step.
    The review shows each id with the artist it was matched to,
    `Name (id)`. What the tab added is remembered (`staged`, and
    `staged_name`/`staged_sort` for decision 96) and offered again once
    the draft loses it: a change removed, the draft discarded, or a
    revert applied (`musicbrainz::forget_staged`; found in the review of
    2026-11-29). Artists whose files carry the id count as added (nothing
    to offer). The page's words are "your draft" throughout, as
    elsewhere ("Add the ids to my draft").
    Manage gets an **Artists** tab: counts, "Add the ids to my draft" while matches
    are unstaged, To review (each artist with our albums and the
    candidates: type, country, years, albums in common, a link to
    MusicBrainz; "This one", "None of these", or a typed link or id),
    Matched, No match yet, and "Look up again". The Overview counts
    matched artists and says how many wait for review.
95. **MusicBrainz is the operator's switch** (`CDRACK_MUSICBRAINZ`, off;
    `CDRACK_MUSICBRAINZ_URL`). One request a second, a `CDRack/<version>
    ( <source> )` user agent, answers cached 30 days in `mb_cache`. Sent:
    artist names and candidate ids; our album titles stay here. A
    background job keeps every library's rows in step and looks up one
    waiting artist at a time; a failed lookup keeps it waiting, with the
    error shown. Tests (`artists_pg.rs`, a stand-in): certain, to review
    (ours first), not found, from the files; a typed link picked, rubbish
    refused; staged only when complete; applied, written into a FLAC and
    an MP3 (read back as the ids) and undone to the exact bytes; asking
    again served from the cache; readers refused; the tab with the
    switch off.

96. **Differences with MusicBrainz, as suggestions** (phase 6 step 2,
    2026-11-29). After matching, the job fetches each matched id's name
    and sort name (`/ws/2/artist/{id}`, cached; `mb_name`, `mb_sort` in
    `artist_matches`, cleared whenever the match changes). The Artists
    tab's Differences view lists matched artists whose name differs from
    MusicBrainz's in any way (case and accents included: those are the
    usual fixes; the plan said "beyond case and accents", changed because
    that hid most real ones), or whose sort name differs (no sort name of
    ours is fine when MusicBrainz sorts by the name itself). "Use
    MusicBrainz's" stages the name in place of ours at its position in
    every track's artists and album artists, or the sort name on tracks
    where the artist is the only artist or album artist; shown "In your
    draft" until applied. "Keep ours" remembers MusicBrainz's value it
    declined (`kept_name`, `kept_sort`) and hides the suggestion until
    MusicBrainz says something else. A rename that changes the folded name
    makes a new artist on the next regroup: its row starts over (`files`
    once its ids are applied), and the old row goes (`sync` now drops every
    row without tracks). Tests (`artists_pg.rs`): a spelling and a sort
    difference found, one staged on the right track, one kept, none left
    after applying. The Overview says how many differ.
97. **Recommendations from ListenBrainz** (phase 6 step 4, 2026-11-29; the
    owner skipped spike S6). Source: ListenBrainz's labs similar-artists
    data (`/similar-artists/json?artist_mbids=&algorithm=`, no key; the
    algorithm is `recommend::ALGORITHM`, one place to change). Checked by
    hand once: a flat list of `artist_mbid`, `name`, `comment`, `score`.
    Chosen over Deezer because it speaks MusicBrainz ids, so a suggestion
    we own is found by id, not by name; open data. Deezer not used.
    - The operator's switch `CDRACK_RECOMMENDATIONS` (off;
      `CDRACK_LISTENBRAINZ_URL`). A job fetches each matched id's list
      (states files, certain, owner; so ids from the files work without
      `CDRACK_MUSICBRAINZ`), one request a second, the top 50 kept in
      `similar_artists` (migration 0031), refreshed after 30 days; a
      failure keeps the last list and is tried again after a day.
    - Seeds: the person's most played matched artists of the last 90
      days (with a list). "Because you play X" (up to two shelves, each
      needing three albums): one album we own (album artist, readable
      libraries, a different one each day) per similar artist, those the
      person did not play in 30 days first, then by score. "Not in your
      library" (`users.recommend_outside`, a box in Settings, off): up to
      12 similar artists no readable library has, by id or by name, scored
      over all seeds, each saying which of the person's artists it is
      like, linked to MusicBrainz, labeled on every card, never playable.
    - Web: Home after "Jump back in"; the outside row has dashed cards
      with no cover or play button. Phone: `GET /api/v1/recommendations`
      (album ids and outside artists), fetched at each catch-up and kept
      for offline (`refresh_recommendations`, `recommendations` in the
      client and FFI); app A32.
    - Tests (`recommend_pg.rs`, a stand-in): one request per matched id;
      the shelf holds our albums by similarity, not the seed or an
      unrelated artist; nothing outside unless asked; the web shelf and
      opt-in; the phone's answer; a failed refresh keeps the list.
98. **The lookup jobs ride out busy services and refused songs** (0.9.1,
    2026-11-29, seen on the owner's server: MusicBrainz answered 503 to
    every lookup, LRCLIB 400 to one song, and neither queue moved).
    - A busy answer (503 or 429) is asked again within the same request,
      up to `musicbrainz::BUSY_TRIES` (6) times, waiting the larger of
      `Retry-After` and a doubling of the spacing (2 to 32 s), at most a
      minute; one request at a time throughout. MusicBrainz sheds load
      for everyone this way (`x-ratelimit-zone: global`, `Retry-After:
      1`; about 60% of searches refused when checked), and one artist
      takes up to four requests, so without it almost none got through.
      The same for LRCLIB and ListenBrainz. After the last try the job
      pauses a minute as before; the artist goes behind the others.
    - LRCLIB's 400 (`Refused`, its reason kept) counts as "not found" for
      that song (asked again in 30 days) so the songs after it are asked;
      before, the job asked the same song once a minute forever. The
      queue also leaves out songs LRCLIB cannot take: an empty title or
      artist, or a length outside 1 s to an hour (its rule); a lookup by
      hand says so (`LookupError::Length`).
    - The Artists tab says when a lookup failed in the last quarter hour.
    - Tests: `busy_pg.rs` (stand-ins busy twice per request, always busy,
      a 400, an hour-long song).
99. **Writes run in the background and commit as they go** (0.9.2,
    amends 41, 2026-12-07, seen on the owner's server: "Write 4011 files" wrote 34,
    277 and 38 files over three tries and the count never moved).
    - Cause: Write ran the whole batch inside the POST and one catalog
      transaction (`scan::edit_library`). The proxy gave up on the request
      long before 4,000 files were done, the server dropped the handler,
      and the transaction rolled back: the files and their journal rows
      (committed on their own) stayed, the catalog and the overlay did
      not.
    - Now Write, Save lyrics, the leftover cleanup and Undo each start a
      run (`writeback::start`, table `write_runs`, migration 0032) on a
      spawned task, holding the library (`scan::Held`: the advisory lock
      on a detached connection, closed if the task dies). The POST
      redirects to `/libraries/{id}/write?run=N`; the page polls every
      2 s with progress (songs done of total) and a Stop
      (`.../write/runs/{run}/stop`) that takes effect after the part in
      hand. The preview lists wait while a run goes. The outcome is kept
      on the run row and shown when it ends (the cleanup's too, on the
      Files tab).
    - Each part of `writeback::PART` (25) songs is one transaction plus
      its albums' regroup and covers. A stop, a crash or a restart keeps
      every committed part; `finish_interrupted` closes open runs at
      start. A run takes every pending song (no `SHOW` cap); one batch per
      run, so one Undo still covers it.
    - A file whose size and mtime match this server's last `written`
      journal row for it, though not the catalog's, is taken as known
      and written again (the state the cut-off writes left), instead of
      being skipped as changed on disk.
    - Tests: `writeback_pg.rs` follows runs (`Browser::post_run`);
      `a_write_the_catalog_missed_is_taken_up_again`.
100. **Empty comments stay, and a failed check skips one file** (0.9.3,
    amends 41 and 99, 2026-12-07, seen on the owner's server: one FLAC stopped every
    run with "a tag entry outside the written fields changed").
    - Cause: lofty's Vorbis comment writer leaves out every entry with an
      empty value (`COMMENT=`), while its reader keeps them. The check
      caught it, as meant. `write::edit_flac` now writes the
      VORBIS_COMMENT block again from its own list (`put_vorbis_block`:
      vendor and every entry in order, empty values too) whenever that
      list holds an empty value; other files keep lofty's output as is.
    - A file whose in-memory check fails is skipped with the reason, and
      the run goes on: nothing reached the disk, and the failure is about
      that file. Before, it stopped the run, and since the files before it
      were done, every new run stopped at the same file. A failure once
      the disk is touched (the replace, the read-back) still stops the
      run, and so does any failure while undoing.
    - Tests: `write_files.rs` `empty_comments_stay` (fails with the
      owner's message without the fix).

## Roadmap

1. Phase 1 (planned, `docs/plans/phase-1.md`): workspace, core tag model and
   identity, scanner and catalog, accounts and libraries, design system,
   browse and search, streaming and transcoding, the web player.
2. Phase 2: metadata editor (changesets, batch, cover art, history,
   write-back journal), ReplayGain job, lyrics job and display.
3. Phase 3: playlists (manual, smart, shared, collaborative), friends,
   listens, scrobbling, stats dashboard with privacy scopes.
4. Phase 4 (planned 2026-11-22, `docs/plans/phase-4.md`): Android app
   (pairing, downloads, cache, offline listens, data management),
   `cdrack-client` and `cdrack-ffi`.
5. Phase 5 (planned 2026-11-24, `docs/plans/phase-5.md`): Wrapped.
6. Phase 6 (planned 2026-11-29, `docs/plans/phase-6.md`): the optional
   greeting, artist matching with MusicBrainz (ids kept in CDRack, then
   written to files), recommendations.
7. Maybe later: Subsonic door, ListenBrainz scrobbling, external login
   providers.

## Invariants

- No library file is written outside the write-back action (decisions 4, 8).
- No derived file is created inside a library root. Two exceptions, both
  from the write page only, journaled and undoable like the tag writes:
  an uploaded cover as the folder's `cover.jpg` or `cover.png` (decision
  85), and lyrics living only in CDRack as `.lrc` files (decision 87).
- No metadata change applies without the owner pressing Apply.
- A rescan never loses edits, playlists or listens of a track that moved.
- Nothing is reachable without an account on this server.
