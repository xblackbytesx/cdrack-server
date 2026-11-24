# Phase 4 plan: CDRack in your pocket

Goal: each member of the household has CDRack on their phone. They pair
it once from the web app, browse and search the libraries they may read,
and play with the web player's quality: gapless, ReplayGain, lock screen
and headphone controls, synced lyrics. Albums and playlists download for
offline use, and what is played offline reaches the listen log (and
Last.fm) when the phone is back online. Streaming quality follows the
network, and the app shows what it stores and lets you cap it.

The contract is `AGENTS.md` (decisions 1, 2, 3, 10, 12, 13, 16 and 17
cover this phase; the crates `cdrack-client` and `cdrack-ffi` are planned
there); this plan does not override it. The app lives in `/workspace/cdrack`
with its own `AGENTS.md`; this repo's `AGENTS.md` stays the contract for
both.

## In scope

- Server: `/api/v1` with device tokens, pairing (decision 16) and the
  Devices page in Settings; catalog sync; streams and downloads by token.
- `cdrack-client` (Rust): the phone's SQLite store, sync, the offline
  listen queue, download and cache bookkeeping. `cdrack-ffi`: UniFFI
  bindings over it and the parts of core the phone needs.
- The Android app (Kotlin, Compose, Media3, no Play Services): pairing,
  home, library, album, artist and playlist pages, search, likes, manual
  playlist editing, now playing with queue and lyrics, settings.
- Playback: gapless, ReplayGain (off, track, album, auto), media session
  (lock screen, notification, Bluetooth and wired headset buttons), a
  stream cache, quality by network (decision 12).
- Downloads: albums, playlists (smart ones too) and liked songs, kept in
  step with the server; storage caps; offline mode.
- Release: a signed APK from CI next to the server's release.

## Out of scope

Wrapped (phase 5). In the app: the metadata editor, admin pages, the smart
playlist rule editor (smart playlists play and download; rules are edited
on the web), friend management and the stats dashboard (web only for now).
Chromecast and Android Auto (both need Google Play Services; decision 1).
iOS. A Subsonic door (decision 3).

## Decisions to settle in step 0

1. **Media3 plays.** ExoPlayer in a `MediaLibraryService`: the standard
   media session, notification and lock screen, headset buttons, and a
   playlist that Media3 plays back to back on one audio track. Gapless
   depends on the formats: FLAC has no padding, MP3 has its LAME header
   (Media3 reads the encoder delay and padding), Opus has its pre-skip.
   Spike S5 measures it before anything is built on it (below).
2. **ReplayGain as an audio processor.** Player volume changes are not
   tied to the sample where a track ends; a gain stage in the audio
   pipeline is. Gain from the track's effective ReplayGain (the same
   values the web player gets), peak-limited so it never clips; the
   modes are the web's (off, track, album, auto: album gain when the
   neighbors in the queue are from the same album). The phone keeps its
   own setting (decision 10), starting from the account's. Checked in S5.
3. **The phone keeps a copy of the catalog it may read.** `cdrack-client`
   mirrors albums, artists, tracks, the person's playlists and likes into
   SQLite and keeps it current by delta sync: the server numbers changes
   and the phone asks for everything after the last number it has.
   Browsing is local (instant, and the same online and offline); search
   asks the server when online (typo tolerance, decision 32) and the
   local store when offline. The household library (about 12,000 tracks)
   is a few MB; the perf test checks a first sync at 200,000 tracks.
   Losing a grant removes that library from the phone at the next sync,
   downloads included. The alternative, browsing the server live and
   keeping only downloads locally, needs two UIs for online and offline
   and leaves offline browsing empty; not recommended.
4. **One shared contract for the API.** The `/api/v1` request and answer
   types live in `cdrack-core::api` (serde), used by the server and by
   `cdrack-client`, so both sides are checked by the compiler; a doc in
   `docs/api-v1.md` describes them for people. The web player's own
   `/api/*` stays as it is and stays internal; everything the phone
   needs gets a `v1` route. `v1` changes only by adding fields; a field
   the phone does not know is ignored.
5. **Device tokens, not sessions.** Pairing per decision 16: the phone
   asks the server for a pairing code and shows it (with a QR of the
   code for a second phone); the person enters it on the web, under
   Settings, Devices, sees the device's name and approves; the phone,
   polling, receives a token. Codes are short-lived (10 minutes), single
   use and throttled. The server keeps only a hash of each token. Devices
   are listed with last use, renamable and revocable; revoking ends the
   token at once. Disabling an account ends its devices. On the phone the
   token is encrypted with an Android Keystore key. Requests carry it as
   `Authorization: Bearer`; the Origin check of decision 30 does not apply
   to bearer requests (no cookies, no cross-site risk), and cookies do not
   work on `v1`.
6. **Rust does the bookkeeping, Kotlin does the device.** `cdrack-client`
   owns the store, sync, the listen queue and downloads (planning,
   fetching with resume, verifying, deleting), tested with `cargo test`
   against a real server. Kotlin owns playback (Media3, which streams with
   the token in a header), the UI, and scheduling (WorkManager starts sync
   and downloads under its network and battery constraints and calls into
   Rust). HTTP in Rust uses rustls with the system's roots plus
   user-added CAs (a self-signed household CA works on both sides).
7. **Downloads are whole files, checked.** A download asks for a quality
   (original, Opus 160 or MP3 320; original by default, the owner's
   answer) and gets a complete file with its length and hash; the
   server finishes a transcode in its cache before sending it rather
   than streaming it as it encodes. Files live in the
   app's own storage (encrypted with the phone, removed with the app).
   Downloaded albums and playlists stay in step: new tracks download,
   removed ones go. Downloads run on Wi-Fi only unless the person allows
   mobile data.
8. **The stream cache is separate from downloads.** Media3's cache keeps
   recently streamed tracks under a cap (default 2 GB) and evicts the
   least recently used; downloads are never evicted. The next track in
   the queue is fetched ahead so it starts without a gap on a slow
   network.
9. **Quality follows the network.** Settings for Wi-Fi and for mobile
   (and metered Wi-Fi counts as mobile): original, Opus 160 or MP3 320.
   Default: original on Wi-Fi, Opus 160 on mobile. A downloaded track
   always plays from the download, whatever the network. Offline mode
   shows and plays only what is downloaded or cached.
10. **Offline listens.** The phone applies the listen rule (decision 44,
    `cdrack-core::listen` through ffi), queues listens with their own ids
    in SQLite and sends them in batches of up to 500 when online; the
    server already takes duplicates calmly. Last.fm takes listens up to
    14 days old (decision 55); older ones stay in CDRack's log only.
    Now playing goes out only when online.
11. **The design follows the web's.** Compose with the CDRack tokens
    (dark first, the same theme names) and the album accent from the
    server (decision 17), not Material's dynamic color; Material 3
    components where they fit. Accessible: TalkBack labels, touch targets,
    font scaling.
12. **Android 15 and later** (minSdk 35, the owner's usual target).
13. **Distribution.** A release APK signed with the project key, built by
    CI on tag and attached to the release; installed and updated with
    Obtainium. F-Droid can come later (the app has no Play Services and
    no proprietary libraries, so nothing stands in the way).
14. **Where the server is.** The phone talks to the address it was
    paired with: public through a proxy, or private over a VPN such as
    NetBird (the owner's case); the code is the same. A server it cannot
    reach makes the app behave as offline (decision 9's offline mode,
    entered and left on its own), never an error on every screen. Plain
    `http` only for addresses on the local network, by explicit choice
    when pairing.

## Spike S5: gapless and ReplayGain on Media3

Before step 1. In the sandbox: Media3 plays a queue under Robolectric into
a capturing audio sink, and the output is compared sample by sample with
the decoded originals, as S2 did for the browser:

- FLAC to FLAC, MP3 (real LAME) to MP3, Opus to Opus, at 44.1 and 48 kHz:
  no samples lost or added at the boundary.
- A boundary between formats or sample rates (FLAC 44.1 to Opus 48):
  what happens (a short gap is acceptable there and is written down).
- The ReplayGain processor: gain applied from the first sample of the
  next track, peak limit holds.
- The server's Opus and MP3 transcodes, as downloaded and as streamed.

Then a spike APK for the owner's phone plays the S2 sweep split across two
tracks; the owner listens for a click. Decisions 1 and 2 are settled on
the result; if Media3 cannot be made sample-exact for a format, that
format plays with a labeled gap on Android, as Opus does on the web.

## Step 0: settle the decisions above

**Settled 2026-11-22** (decisions 57 to 70) with S5 in the sandbox and
three rounds on the owner's Pixel 10 Pro: FLAC, MP3 and ReplayGain exact;
Opus off by one decoder buffer, fixed and confirmed in step 5 (decision
57). S5 also found that the
server's piped transcodes lose the MP3 gapless header and the WebM
duration and cues (decision 64, fixed in step 2).

Record them in `AGENTS.md` as decisions 57 onward, with the owner's
answers to the questions at the end and S5's results.

## Step 1: devices and pairing (server)

- `devices` (account, name, token hash, created, last used, revoked) and
  `pairings` (code, poll secret, device name, expiry, approved by); the
  bearer extractor for `v1`; throttles on asking for codes and on
  entering them.
- Settings, Devices: enter a code, approve or refuse, list, rename,
  revoke. Account disable and passphrase reset end devices.
- `cdrack-core::api` with the first types; `docs/api-v1.md` begins.
- Tests: the whole pairing flow, expiry, reuse, throttling, revocation
  taking effect on the next request, cookies refused on `v1`.

## Step 2: sync, streams and downloads (server)

- A change sequence on catalog rows the phone mirrors (albums, artists,
  tracks with their effective tags, ReplayGain and accent; playlists and
  their entries; likes; grants) with tombstones; `GET /api/v1/sync?after=`
  pages through changes for the libraries the device's account may read.
  Edits applied by the owner, scans and grant changes all advance it.
- `v1` routes for streams (ranges, as the web), covers, lyrics, search,
  listens, now playing, likes and manual playlist edits (same rules as
  the web: `playlists::access`, decision 47).
- Downloads: a complete file per quality, with length and SHA-256.
- Transcodes written to a seekable file, not a pipe (decision 64), so
  MP3s keep their LAME gapless header and Opus files their duration and
  seek index; the web player's MP3 quality gains from it too.
- Perf: a first sync of 200,000 tracks pages under 100 ms each; a delta
  after one album edit is one small page.
- Tests: grants (a revoked library disappears from the next sync), edits
  and rescans flowing into the sequence, hidden playlist entries
  (decision 46) never sent.

## Step 3: cdrack-client and cdrack-ffi (this repo)

- `cdrack-client`: SQLite store with migrations, sync, the listen queue
  with the listen rule, download plans (what an album, playlist or liked
  songs needs at a quality), fetch with resume and hash check, storage
  totals and caps, offline search over the store.
- `cdrack-ffi`: UniFFI over the client, async where it waits on the
  network; Android arm64 and x86_64 builds with `cargo-ndk`, checked in
  CI.
- Tests: against the real server (embedded Postgres, as the server's
  tests), including interrupted downloads, revoked tokens, a grant removed
  mid-download, and a queue of offline listens arriving out of order.

## Step 4: the app's skeleton (`/workspace/cdrack`)

- Repo, `AGENTS.md`, Gradle with the Rust library built by `cargo-ndk`,
  Compose, the CDRack theme tokens, CI building a debug APK on every push
  and a signed release APK on tags.
- Pairing: server address, the code and QR, waiting for approval, the
  token into the Keystore; first sync with progress.
- Settings shell: server, account, sign out (revokes this device).

## Step 5: playback

- The `MediaLibraryService` with ExoPlayer, the queue (play next, add to
  queue, shuffle, repeat), the ReplayGain processor, quality by network,
  the stream cache and the next track fetched ahead.
- Now playing: large cover in the album's accent, scrubber, queue, synced
  lyrics that follow and jump on a tap; the mini player on every page.
- Notification, lock screen, Bluetooth and wired buttons, audio focus
  (calls, navigation prompts), pause when headphones are unplugged.
- Listens through the client's queue; now playing when online.
- Gapless as S5 left it (decisions 57, 58): float output, the MP3 delay
  correction for `c2.android.mp3`, the gain taken at the sink's
  configure, Opus end padding from the server (the last packet's samples
  past the final granule, sent with the track) handed to Media3's
  trimmer, and a repeated equal configure for the same track not
  forwarded. Confirmed on the owner's phone with Opus from the server
  before Opus is called gapless; the spike's harness
  (`spikes/s5`, git-ignored) can measure it. Built 2026-11-24 with the
  trim in the app's own sink instead (app decision A11).

## Step 6: browsing

- Home (jump back in, recently added, playlists), library (albums,
  artists, playlists, liked), album, artist and playlist pages, search
  as you type (server online, store offline).
- Likes; add to playlist; create, rename, reorder and remove in manual
  playlists the person may edit; smart and shared playlists play.
- Checked on the sandbox emulator image if it runs, otherwise with
  Compose screenshot tests at phone and tablet sizes, both themes, large
  font. Built 2026-11-24 (app decisions A15 to A18), checked with
  screenshot tests: the sandbox has no emulator. Reordering is move up
  and move down in a song's menu.

## Step 7: downloads and offline

- Download an album, a playlist or liked songs; progress and failures in
  a Downloads page; WorkManager constraints (Wi-Fi only unless allowed,
  not on low battery).
- Storage page: downloads and stream cache sizes, caps, remove per item
  or all.
- Offline mode: only what is on the phone shows and plays; listens queue
  and send later.
- Built 2026-11-24 (app decisions A19 to A22): plain WorkManager work, no
  foreground notification (parts resume when the system stops it); one
  Downloads page holds storage too; offline is automatic when the server
  cannot be reached, and a switch.

## Step 8: release and hand-off

**Prepared 2026-11-24**: version 0.5.0; the README's feature list; the
deploy guide's Phones section (Obtainium, pairing, addresses, removing a
phone) and the 0.5.0 upgrade note; the app's `cdrackCoreRef` pinned to
`v0.5.0` and its README; privacybox's `docs/cdrack.md` gains the phone,
staged. The tags (server first: the app's CI builds the core from
`v0.5.0`), the CI runs and the exit criteria are the owner's.

- Server `v0.5.0` with `/api/v1`; app `v0.1.0` APK on the release;
  install and pairing in the deploy guide and in privacybox's
  `docs/cdrack.md`.
- Exit criteria: each household phone paired; a week of use with at
  least one day offline (a trip, airplane mode); gapless heard right on
  a live album; listens from the phones in the log and on Last.fm;
  downloads survive an app update; battery use unremarkable.

## The owner's answers (2026-11-22)

1. Phones: minSdk 35, the usual target (decision 12).
2. Downloads in original quality by default (decision 7).
3. The owner reaches the server over NetBird only; others may use a
   public address. Both are supported (decision 14).
4. Obtainium for installs and updates (decision 13).
