# Phase 3 plan: listening becomes personal

Goal: every member of the household has their own CDRack. What they play
is logged, scrobbled to Last.fm if they want, and turned into stats they
can share with friends on the server. They keep manual and smart
playlists, share them, and build them together. Nothing is public
(decision 14); the library and its files are untouched by all of it.

The contract is `AGENTS.md` (decisions 2, 6, 13, 14 and 15 cover this
phase); this plan does not override it.

## In scope

- The listen log: the web player reports what was played; play counts,
  last played, "Jump back in" on home.
- Likes: a heart on tracks and albums, per person.
- Manual playlists: create, add from anywhere, reorder, remove, play,
  covers from their albums.
- Friends and sharing: friend requests on this server; a playlist is
  private, shared with friends or with everyone here, read-only or
  collaborative.
- Smart playlists: rules (genre, year, added, plays, last played, liked,
  artist, format...) kept as a tree and compiled to SQL, live.
- Scrobbling to Last.fm, per person, from the listen log.
- The stats dashboard: tops, listening time, when you listen, with the
  privacy scope of decision 14.

## Out of scope (later phases)

The Android app and its offline listen queue (phase 4; this phase makes
the listen API ready for it), Wrapped (phase 5), ListenBrainz and other
scrobblers (decision 13 keeps the door open), public links of any kind
(never, decision 14), ratings beyond likes.

## Decisions to settle in step 0

1. **What counts as a listen.** Last.fm's rule: the track is at least
   30 s long and was heard for half its length or 4 minutes, whichever
   comes first. Heard means played, not skipped over: seeking forward
   does not count the skipped part. Recommended: adopt it, so the log,
   the stats and Last.fm agree.
2. **Listens are idempotent.** Each listen carries a client-made id; the
   server keeps the first. The web player sends at the moment the rule is
   met and again on unload if it could not; Android (phase 4) will send
   batches with the same ids after being offline.
3. **Who sees a shared playlist's tracks.** Everyone sees only the tracks
   of libraries they may read; the others stay in the playlist, hidden
   for them, never removed. A missing track shows greyed; a purged one
   leaves the playlist.
4. **Sharing scopes.** Private, friends, or everyone on this server; read
   only or collaborative (collaborators add, remove and reorder; only the
   owner renames, changes sharing or deletes, decision 15). The same three
   scopes as the stats dashboard.
5. **Last.fm needs the operator.** Last.fm requires an API account (key
   and shared secret), created once by the operator at last.fm/api and set
   as `CDRACK_LASTFM_KEY` and `CDRACK_LASTFM_SECRET`; without them the
   option does not show. Each person connects in Settings through Last.fm's
   own sign-in, which needs the server's public address declared as
   `CDRACK_PUBLIC_URL` (declared, never guessed from a request). The
   session key Last.fm returns is kept in the database; disconnecting
   deletes it, and Last.fm can revoke it from its side.
6. **Charts without scripts from elsewhere.** The dashboard's charts are
   SVG made on the server, styled by the design system's tokens; no chart
   library, nothing the CSP would have to allow.

## Step 0: settle the decisions above

**Done 2026-11-22** (decisions 44 to 49). The owner's answers: no Last.fm
history import, no Navidrome playlists (both start fresh); the sharing
scopes as proposed, read-only or collaborative at either shared scope,
private and read-only by default.

Record them in `AGENTS.md` as decisions 44 onward, with the owner's
answers to the questions at the end of this plan. No spike is needed:
nothing here depends on a library or browser behavior we have not
measured, except Last.fm's API, which step 6 tests against a stand-in and
then once for real with the owner's account.

## Step 1: the listen log

**Done 2026-11-22** (decision 50).

- `listens (id, user, track, client_id, started_at, played_ms, source,
  scrobble state)`, unique per user and client id.
- The web player measures heard time (only while playing, seeks
  excluded), sends a listen when the rule is met, retries from
  localStorage after a reload.
- `/api/listens` takes one or a batch (for Android later); refuses tracks
  the user cannot read and times in the future.
- Per user: play count and last played per track, kept by the listen
  insert (no counting at request time, the 100 ms rule); home's "Jump back
  in" fills with recently played albums.
- Tests: the rule at its edges, seeks, duplicates, batches, access.

## Step 2: likes

**Done 2026-11-22** (decision 51).

- A heart on track rows, the album hero and the player; `likes (user,
  track | album, at)`. A "Liked" page: songs and albums.
- Likes are personal; they feed smart playlists and stats.

## Step 3: manual playlists

**Done 2026-11-22** (decision 52).

- `playlists (owner, name, description, scope, collaborative, created,
  updated)` and `playlist_tracks (playlist, position, track, added_by,
  added_at)`; the same track may appear twice.
- Add from track rows, the album hero (the whole album), search results
  and the now-playing panel ("Add to playlist" with a list of playlists
  you may add to, and "New playlist"). Remove; reorder by dragging and by
  keyboard (move up and down buttons, as accessible as dragging).
- The playlist page: a cover from up to four of its albums, total length,
  play and shuffle through the existing queue API, the rows as on album
  pages. "Your playlists" in the navigation.

## Step 4: friends and sharing

**Done 2026-11-22** (decision 53). Requests go by account name with no
directory of accounts (decision 53 says why).

- `friendships (requester, addressee, state, created, accepted)`: a
  request by account name, accept or decline, remove. Every account sees
  the list of names on the server only when sending a request.
- Playlist scopes and collaboration as decided; shared playlists appear
  under "Shared with you"; a collaborator's adds show who added them.
- Access is checked in one place, as `libraries::readable` is for music.

## Step 5: smart playlists

**Done 2026-11-22** (decision 54). Changed from this plan: at most 1,000
songs (the queue's size); limits in minutes rather than hours; text rules
have a 150 ms budget at 200k tracks, the rest stay under 100 ms.

- A rule tree: groups (all of / any of) of conditions on genre, year,
  decade, added date, artist, album artist, album, format, length, play
  count, last played, never played, liked; a sort (random, added, plays,
  last played, title) and an optional limit (tracks or hours).
- Compiled to SQL in one module with bound parameters only, filtered by
  the viewer's readable libraries; plays and likes are the viewer's own,
  so a shared smart playlist is personal to whoever opens it.
- The editor shows the matching count live (htmx) and the first rows.
- `perf_pg` gains smart playlists at 200k tracks: under 100 ms.
- A few starting points, offered not forced: most played this year,
  liked and not played in six months, recently added.

## Step 6: scrobbling to Last.fm

**Done 2026-11-22** (decision 55), against a stand-in; the real run is the
owner's. Only listens from after connecting are sent.

- Settings: connect and disconnect Last.fm (web auth, decision 5 of this
  plan). Now playing is sent when a track starts; each listen is
  scrobbled from the log by a background sender (batches of up to 50,
  retries with back-off, Last.fm's 14-day limit for old listens; listens
  older than that are marked unsent, never dropped from the log).
- Artist, title, album, album artist, track number and duration as the
  catalog shows them (the owner's edits included).
- Tested against a stand-in Last.fm; then once for real by the owner.

## Step 7: the stats dashboard

**Done 2026-11-22** (decision 56). The perf test called for rollups, kept
by triggers; the time zone is the server's (`CDRACK_TIMEZONE`).

- Periods: the last 7 days, 4 weeks, 12 months, a calendar year, all
  time. Top artists, albums, tracks (plays and time), listening time per
  day, hours of the week as a heat map, new this period (first listens),
  albums finished front to back.
- Per person: the privacy scope (just me by default, friends, everyone
  here, decision 14) in Settings; friends' dashboards are a click away
  when their scope allows.
- Aggregates come from indexed queries over the log with the 100 ms rule
  checked by a perf test at a few years of one household's listens;
  precomputed daily rollups only if the test says so.

## Step 8: release and hand-off

**Prepared 2026-11-22**: version 0.4.0, the README's feature list, the
deploy guide (Last.fm, `CDRACK_PUBLIC_URL`, `CDRACK_TIMEZONE`, the first
start building the stats); privacybox's `apps/cdrack` passes `TIMEZONE`,
the Last.fm key and secret and its own address, staged. The tag, the CI
run and the exit criteria are the owner's.

- `v0.4.0` (v0.3.0 went out after step 3, 2026-11-22, so the listen log
  starts filling early); the deploy guide gains the Last.fm settings and
  `CDRACK_PUBLIC_URL`; privacybox's `apps/cdrack` passes them.
- Exit criteria: the household listens for a week and the log matches
  what was played; each person who wants it sees scrobbles on Last.fm;
  playlists are made, shared and edited together; the dashboard reads
  right to the people it belongs to.

## Questions for the owner

1. Import your Last.fm history into the log (so stats and the later
   Wrapped start with years of listening), or start the log fresh?
2. Import playlists from Navidrome (M3U export), or start fresh?
3. Sharing scopes as proposed (private, friends, everyone here; read only
   or collaborative), or friends only?
