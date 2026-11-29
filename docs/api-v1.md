# CDRack API v1

The phone's contract (decision 60). The types are `cdrack_core::api`,
shared by the server and `cdrack-client`; this page describes them.

- Base: the address the phone was paired with, then `/api/v1`.
- JSON in and out (`content-type: application/json`), UTF-8.
- `v1` only grows: new calls and new fields, never removed or changed
  ones. Ignore fields you do not know; fields added later are optional.
- Every answer is `cache-control: no-store`.
- Refusals carry `{ "error": "<code>", "message": "<sentence for the
  person>" }`. Codes so far: `bad_request` (400), `unauthorized` (401),
  `forbidden` (403), `not_found` (404), `bad_name` and `invalid` (422),
  `throttled` (429), `internal` (500). Audio answers 503 with plain text
  when the server cannot transcode.
- Ids are numbers; times are milliseconds since 1970.

## Authentication

Every call except pairing needs a device token:

```
Authorization: Bearer <token>
```

Cookies are never read on `v1`. A missing, unknown or revoked token, or a
disabled account, answers 401 with `www-authenticate: Bearer`: the phone
should forget the token and offer to pair again. Tokens do not expire;
the person removes devices under Settings, Devices on the web, and an
admin disabling the account or resetting its passphrase removes them all.

## Pairing

1. `POST /api/v1/pairings` with `{ "device_name": "Pixel 10 Pro" }`
   (1 to 64 characters). Answers 201:

   ```json
   { "code": "ABCD-EFGH", "poll": "<secret>", "expires_in_s": 600,
     "interval_s": 3, "approve_path": "/settings/devices?code=ABCD-EFGH" }
   ```

   Show the code (and, if you like, a QR code of the server address plus
   `approve_path`, which only fills the code in). Keep `poll` to yourself.
   At most 10 codes per client address per 15 minutes (429 after).
2. The person signs in on the web, opens Settings, Devices, types the code
   (case, spaces and dashes do not matter), sees the device's name, and
   approves it (optionally under another name) or refuses.
3. `POST /api/v1/pairings/poll` with `{ "poll": "<secret>" }` every
   `interval_s` seconds. Answers 200 with `state`:
   - `waiting`: poll again.
   - `approved`: `token` and `me` are in this answer, the only time the
     token is ever sent. Store it encrypted (Android Keystore).
   - `refused`: the person said no.
   - `expired`: the code ran out (10 minutes), was already collected, or
     never existed. Ask for a new one.

   After `approved` or `refused` the pairing is gone; polling again says
   `expired`.

## Calls

`GET /api/v1/me`: who the token is.

```json
{ "account": { "id": 1, "name": "kim", "display_name": "Kim" },
  "device": { "id": 7, "name": "Pixel 10 Pro" },
  "server_version": "0.8.0", "replay_gain": "off", "hide_greeting": false }
```

`replay_gain` is the account's setting on the web (off, track, album,
auto); the phone starts its own setting from it. `hide_greeting`: the
person turned the greeting on home off (decision 91); the phone follows.

`POST /api/v1/me/unpair`: the phone removes its own device (signing out).
Answers 204; the token stops working at once.

## Sync

`GET /api/v1/sync?cursor=<cursor>`: the catalog the account may read,
as changes since the cursor (start with none). Keep the `cursor` from
each answer; while `more` is true, ask again at once.

```json
{ "cursor": "1:5821", "more": false,
  "libraries": [{ "id": 1, "name": "Music" }],
  "changes": [
    { "kind": "album", "id": 7, "library": 1, "gone": false, "data": { ... } },
    { "kind": "track", "id": 70, "library": 1, "gone": true } ],
  "playlists": [ ... ], "likes_version": "9f0c..." }
```

- A change carries the whole current row (`Album` or `Track` in
  `cdrack_core::api`; fields without a value are left out) or
  `gone: true`. Apply them in order; a track may arrive before its album.
- `libraries` is the whole list every time: drop everything of a library
  that is no longer listed (downloads included). A library granted later
  arrives whole.
- Tracks carry effective tags (the owner's edits applied), stream facts,
  `size` and `audio_id` (unchanged by retags), `missing` when the file is
  gone, and the ReplayGain the web player uses.
- `playlists` is every playlist the account sees, on every page, each with
  a `version`: fetch the ones whose version changed. `likes_version`
  likewise for `GET /api/v1/likes`.

Up to 1000 changes a page (about 600 bytes each).

## Playlists and likes

- `GET /api/v1/playlists/{id}`: `{ "id", "entries": [{ "entry", "track",
  "added_by" }], "hidden" }`. Entries of libraries the account cannot read
  are never sent; `hidden` counts them. A smart playlist's songs are as of
  now (they follow plays): fetch them when shown.
- `POST /api/v1/playlists` `{ "name" }`: a new private playlist, 201
  `{ "id" }`.
- `POST /api/v1/playlists/{id}/tracks` `{ "tracks": [ids] }`: appended
  (only readable ones), `{ "added": n }`.
- `POST /api/v1/playlists/{id}/entries/{entry}/remove`, and `.../move`
  `{ "to": <entry> }` (it takes that entry's place): 204. Only the owner,
  or collaborators of a collaborative playlist (403 otherwise).
- `POST /api/v1/playlists/{id}/rename` `{ "name", "description" }`
  (description optional, empty for none) and `POST .../delete`: 204, the
  owner only (403 otherwise, 422 for an empty or too long name).
- `GET /api/v1/likes`: `{ "tracks": [ids], "albums": [ids] }`, newest
  first. `POST /api/v1/likes` `{ "track": id, "liked": true }` (or
  `"album"`).

## Search, lyrics, listens

- `GET /api/v1/search?q=`: `{ "artists", "albums", "tracks" }` as ids,
  best first, typo tolerant; show them from the phone's store.
- `GET /api/v1/recent`: `{ "albums": [ids] }`, the albums the account
  played last, newest first (up to 24; the web's "Jump back in").
- `GET /api/v1/recommendations` (decision 97): `{ "shelves": [{
  "because", "albums": [ids] }], "outside": [{ "mbid", "name",
  "comment", "because": [names], "link" }] }`. Shelves are albums the
  account may read; `outside` (artists no readable library has, never
  playable; `link` is the MusicBrainz page) only when the person turned
  it on in Settings on the web. Empty until the operator turns
  recommendations on and similar artists are fetched.
- `GET /api/v1/lyrics/{track}`: `{ "source", "synced", "lines",
  "can_look_up" }` (synced lines carry their start in milliseconds;
  `can_look_up`: the account owns the song's library or is an admin, and
  LRCLIB lookups are on).
- `POST /api/v1/lyrics/{track}/lookup`: asks LRCLIB about the song now
  (decision 89): `{ "lyrics": <as above>, "message" }`, one sentence on
  what LRCLIB had. 403 `forbidden` for anyone else, 409 `lookups_off`,
  422 `untagged` (no title, artist or length), 502 `lrclib` when LRCLIB
  cannot be reached.
- `POST /api/v1/listens` `{ "listens": [{ "id": "<uuid>", "track",
  "started_at", "played_ms" }] }`, up to 500: `{ "accepted",
  "duplicates", "refused": [{ "id", "reason" }] }`. A listen sent twice is
  kept once; refused ones are kept nowhere, do not send them again.
- `POST /api/v1/now-playing` `{ "track" }`: 204.

## Audio and covers

- `GET /api/v1/tracks/{id}/stream/{quality}`, quality `original`, `opus`
  (Ogg, 160 kbps) or `mp3` (320 kbps): the audio, with ranges. A
  transcode not finished yet streams as it is made (no ranges until then).
- `GET /api/v1/tracks/{id}/file/{quality}`: waits until the file is
  complete (up to two minutes, else 503: ask again), then `{ "quality",
  "content_type", "bytes", "sha256" }`, and for Ogg Opus `opus_samples`
  (exact, at 48 kHz) and `opus_padding` (the end padding to hand to the
  player). Download from the stream call (resume with a range) and check
  the length and hash.
- `GET /api/v1/art/{cover}/{256|512|1024}`: a JPEG; content-addressed,
  cache it forever.

## Wrapped (0.6.0)

The account's own year (decisions 74 to 83); computed on request, never
stored, so it needs the server.

- `GET /api/v1/wrapped`: `{ "years": [2025], "announce": 2026 | null }`,
  the years with a Wrapped open (newest first) and the one home announces
  now (December this year's, January last year's).
- `GET /api/v1/wrapped/{year}`: the Wrapped: `year`, `owner`, `complete`,
  `through` (ISO local date), `totals` (`listens`, `ms`, `days`,
  `artists`, `songs`, `albums`), `top_artists` (by time; the first has
  `top_song`), `top_songs` (by plays; `track_id` when playable),
  `top_albums` (by time; `album_id` and `cover` when readable), `genres`,
  `new_artists` (`count`, `top`), `hours` (24 times, local), `pattern`
  (`early_bird`, `daytime`, `evening`, `night_owl`), `biggest_day`,
  `streak`, `on_repeat`, `front_to_back`, `sources`, `last_year`,
  `accents` (`#rrggbb`), `together` (`friends`, `ms`, `shared_artist`,
  `twin`). Times in milliseconds. Absent or empty parts mean "skip that
  card". Refused with 404 and `not_enough` or `not_yet` (the `message` is
  the sentence to show), or `not_found`.
- `GET /api/v1/wrapped/{year}/summary.png`: the summary image (1080 by
  1350), the account's own figures only, for the share sheet; not cached.
- `POST /api/v1/wrapped/{year}/playlist`: `{ "playlist": id }`, the
  private "Top songs {year}" (made once; again, the same one). 422
  `nothing_to_save` when none of the year's songs can be played. Sync
  after it.
