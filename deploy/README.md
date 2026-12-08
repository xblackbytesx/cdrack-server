# Deploying CDRack

CDRack runs as two containers: the released image
(`ghcr.io/xblackbytesx/cdrack-server`, amd64 and arm64) and Postgres 17.
You need Docker with Compose and your music in a folder the host can read.

## Pick a setup

| File | For | Needs |
|---|---|---|
| `docker-compose.yml` | https on your own domain, behind Traefik | Traefik on an external network called `proxy`, with a certificate resolver |
| `docker-compose.no-proxy.yml` | a home network or a VPN, plain http on a port of the host | nothing else |

Another reverse proxy (Caddy, nginx, HAProxy) works too: start from
`docker-compose.no-proxy.yml`, drop its two `environment` lines so
`CDRACK_BEHIND_PROXY=on` and `CDRACK_COOKIE_SECURE=on` from `.env` apply,
and see [Reverse proxy](#reverse-proxy) for what the proxy must do.

## Install

1. Copy the compose file you picked (as `docker-compose.yml`) and
   `.env.example` into your stack directory; `cp .env.example .env` and
   fill it in. `POSTGRES_PASSWORD` and the password in `DATABASE_URL` must
   be the same.
2. Set `PUID`/`PGID` in `.env` to a user that can read your music (the
   server runs as it), create the data folders and give it the cache:
   ```sh
   mkdir -p "$DOCKER_ROOT/cdrack-server/database" "$DOCKER_ROOT/cdrack-server/cache"
   chown "$PUID:$PGID" "$DOCKER_ROOT/cdrack-server/cache"
   ```
3. `docker compose up -d`, then create the first admin; it prints a
   passphrase once (change it under Settings):
   ```sh
   docker compose exec cdrack-server-app cdrack-server user add yourname --admin
   ```
4. Sign in at `https://${SUBDOMAIN}.${DOMAIN}` (behind Traefik) or
   `http://<host>:8080` (no proxy). Under **Libraries**, create a library
   with the folder `/music`, set its owner (only owners and readers see a
   library, admins included) and press **Scan now**. Create accounts under
   **Accounts** and add them as readers.

The first scan reads every file once (a few minutes for a thousand albums,
longer over a network share). Later scans only look at sizes and dates and
run every hour by default.

Without a proxy, keep CDRack on your home network or behind a VPN: plain
http sends passphrases unencrypted, and the phone app accepts `http://`
only for local and VPN addresses (below).

## Phones

The Android app (minSdk 35, no Google services) lives in its own repo,
[github.com/xblackbytesx/cdrack](https://github.com/xblackbytesx/cdrack); each release carries a signed
APK. Install it with Obtainium: add that repo's URL as an app source,
and Obtainium offers every new release.

To pair a phone: open the app, type the address you use on the web, and it
shows a code. On the web, under **Settings, Devices**, type the code (or
scan the QR code the phone shows with a device that is signed in) and
approve. The phone then copies the catalog it may read (a few minutes for
a large library), streams at the quality set for Wi-Fi and mobile data,
and keeps albums, playlists and liked songs for offline use.

- The phone uses the same address and route as the web (`/api/v1`, a
  token per phone instead of a cookie). Plain `http://` is accepted only
  for a local or VPN address (192.168/16, 10/8, 172.16/12, 100.64/10 as
  NetBird and Tailscale use, `.local`, `.lan`, `.home.arpa`); anything
  else needs `https://`. A certificate from a household CA works once the
  CA is installed on the phone.
- Remove a phone under **Settings, Devices**; disabling an account or
  resetting its passphrase removes all its phones. Signing out in the app
  removes it too, with its downloads.
- Listens from the phone are kept on the phone while offline and arrive
  in the log (and on Last.fm) when it is back online.

## Volumes

| Container path | Purpose | Mode |
|---|---|---|
| `/music` | your library (`CDRACK_MUSIC_DIR`) | read-only (read-write only to write tags, below) |
| `/cache` | thumbnails and transcodes (capped by `CDRACK_TRANSCODE_CACHE`) | read-write, `PUID:PGID` |
| Postgres data | catalog, accounts, settings | read-write |

CDRack never writes to `/music` unless you turn on writing tags to files
(below); otherwise keep it mounted read-only. Several
libraries are several folders under `/music` (or several mounts), each
declared as its own library. `/cache` can be deleted at any time: the next
scan makes the thumbnails again and transcodes are made on demand.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL` | required | Postgres connection |
| `CDRACK_MUSIC_DIR` | required (compose) | host folder mounted at `/music` |
| `CDRACK_BIND` | `0.0.0.0:8080` | listen address |
| `CDRACK_CACHE_DIR` | `/cache` | derived files; must be writable or the server refuses to start |
| `CDRACK_BEHIND_PROXY` | `off` | `on` behind Traefik: login throttling uses its `X-Forwarded-For` |
| `CDRACK_COOKIE_SECURE` | `on` | `off` only for plain http on a LAN, or sign-in will not stick |
| `CDRACK_SCAN_INTERVAL` | `1h` | how often libraries are scanned: `30m`, `6h`, `1d` or `off` |
| `CDRACK_SCAN_WORKERS` | `4` | files read in parallel while scanning |
| `CDRACK_TRANSCODE_CACHE` | `20G` | transcode cache size (`500M`, `20G`, `0` for no cap) |
| `CDRACK_TRANSCODE_JOBS` | `2` | ffmpeg encodes at a time |
| `CDRACK_FFMPEG` | `ffmpeg` | the ffmpeg binary (the image ships one) |
| `CDRACK_LRCLIB` | `off` | look up lyrics at lrclib.net for tracks without their own; sends each such track's artist, title, album and duration there (one a second) |
| `CDRACK_LRCLIB_URL` | `https://lrclib.net` | the LRCLIB server (a mirror, if you run one) |
| `CDRACK_MUSICBRAINZ` | `off` | match the libraries' artists with MusicBrainz (Manage, Artists); sends artist names there and asks for the candidates' release groups (one request a second, cached) |
| `CDRACK_MUSICBRAINZ_URL` | `https://musicbrainz.org` | the MusicBrainz server (a mirror, if you run one) |
| `CDRACK_RECOMMENDATIONS` | `off` | recommendations on Home: similar artists for the matched artists' MusicBrainz ids from ListenBrainz (sends those ids there, one request a second, refreshed monthly) |
| `CDRACK_LISTENBRAINZ_URL` | `https://labs.api.listenbrainz.org` | where similar artists come from |
| `CDRACK_TIMEZONE` | `UTC` | where days and hours fall on the stats dashboard and the year a listen counts in for Wrapped, like `Europe/Amsterdam` (checked at start) |
| `CDRACK_LASTFM_KEY`, `CDRACK_LASTFM_SECRET` | unset | offer Last.fm scrobbling (both, or neither; below) |
| `CDRACK_PUBLIC_URL` | unset | the address people open CDRack at, like `https://music.example.com`; Last.fm's sign-in returns there |
| `CDRACK_JOB_WORKERS` | `1` | albums measured for ReplayGain at a time, at the lowest CPU priority (`0` turns measuring off) |
| `CDRACK_ALLOW_FILE_WRITES` | `false` | writing tags to files (also needs a read-write mount, below) |
| `RUST_LOG` | `info` | log level |

Switches accept `on/off`, `true/false`, `1/0`, `yes/no`; anything else
stops the server with an error.

### Last.fm

Create an API account at https://www.last.fm/api/account/create (any
callback URL; CDRack sends its own). Put the key and the shared secret
in `.env` with `CDRACK_PUBLIC_URL`, then restart. Each person connects
in Settings and signs in at Last.fm; CDRack keeps only the session key
Last.fm returns, until they disconnect. Listens from then on are sent in
the background, now playing as tracks start.

### Writing tags to files

Edits live in CDRack's database until the library owner writes them into
the files (Manage, Files). That needs both:

1. `CDRACK_ALLOW_FILE_WRITES=true` in `.env`;
2. the library mounted read-write: drop `:ro` from the `/music` line in
   `docker-compose.yml`. The `PUID:PGID` the container runs as must be
   able to write the music folders.

Only FLAC and MP3 are written, only their own tag (Vorbis comments, ID3v2
in the version the file has), checked in memory before anything reaches
the disk, written to a hidden `.cdrack-write-*` file and renamed over the
original. Every write keeps the original tags in the database and can be
undone from the same page. Take a backup (or a ZFS snapshot) of the
library before the first large write all the same; turn the switch back
off and the mount back to `:ro` when you are done, if you like.

## Reverse proxy

Behind Traefik, point `${SUBDOMAIN}.${DOMAIN}` at it. The app listens on
8080 inside the `proxy` network; nothing is published on the host. The
example router sets no middlewares; add your own (an https redirect,
security headers) with a `traefik.http.routers.cdrack-server-app-secure.middlewares`
label.

Whatever the proxy:

- forward everything to port 8080, including `/api/v1` for the phones;
- pass `Range` requests and answers through untouched, and do not compress
  responses: audio is compressed already and ranges must stay byte-exact
  (CDRack compresses its pages itself);
- set `X-Forwarded-For`, with `CDRACK_BEHIND_PROXY=on`, so login
  throttling sees the real address;
- serve https, with `CDRACK_COOKIE_SECURE=on` (the default).

## Verify

```sh
docker compose ps                                  # both healthy
curl -fsS https://music.example.com/healthz        # ok (no proxy: http://<host>:8080/healthz)
docker compose logs cdrack-server-app | grep -E "ffmpeg found|writing to library files|ReplayGain measuring|LRCLIB|MusicBrainz|Last.fm"
```

Then play an album: the bar fills with its colors and the next track
follows without a gap.

## Backups

Back up the database: besides accounts and the catalog it holds the
owner's edits, uploaded covers, the write journal (what undoes a write to
your files), measured ReplayGain and lyrics. The cache needs no backup:

```sh
docker compose exec -T cdrack-server-db pg_dump -U cdrack cdrack | gzip > cdrack-$(date +%F).sql.gz
```

## Upgrading

Take a backup, set `CDRACK_VERSION` (or keep `latest`), then
`docker compose pull && docker compose up -d`. Migrations run at start.

What each release asks of you, newest first. Every release reads the
`.env` it had; new switches are off until you set them.

- **0.9.3**: keeps empty comments (such as `COMMENT=`) in FLAC files it
  writes, which stopped a write before, and a file that fails its check is
  now skipped with the reason instead of stopping the whole write. No
  migration; phone app 0.4.0.
- **0.9.2**: "Write to files", the leftover cleanup and undo run in the
  background: the Files tab shows progress and a Stop button, and every 25
  songs are saved as they go, so a large write no longer dies when the
  proxy stops waiting. Files an earlier cut-off write left behind are
  picked up by the next Write. One migration; phone app 0.4.0.
- **0.9.1**: a busy MusicBrainz (503) is asked again after a short wait
  instead of stalling the queue, and a song LRCLIB refuses (such as one
  over an hour) no longer holds up the songs after it. No migration; phone
  app 0.4.0.
- **0.9.0**: three small migrations and two optional switches, both off by
  default and both sending artist names or ids out (see the table above):
  `CDRACK_MUSICBRAINZ=on` matches the libraries' artists with MusicBrainz
  (Manage, Artists), and `CDRACK_RECOMMENDATIONS=on` fills Home with
  "Because you play" shelves from ListenBrainz (each person may also turn
  on "Not in your library" in Settings). The greeting on Home can be
  turned off per person. Phones need app 0.4.0.
- **0.8.0**: the owner's tools move under Manage (old links still work);
  owners and admins can look a song's lyrics up at LRCLIB by hand (with
  `CDRACK_LRCLIB=on`). No migration; phones need the app built against
  0.8.0 for the lookup button.
- **0.7.2**: the first release from GitHub: point your compose file at
  `ghcr.io/xblackbytesx/cdrack-server`. Adds Settings, About.
- **0.7.1**: a button on the write page saves lyrics living only in
  CDRack as `.lrc` files beside the songs. No migration.
- **0.7.0**: two small migrations. "Write to files" (with writes allowed)
  also saves an uploaded cover as the folder's `cover.jpg` or `cover.png`;
  admins see the lyrics lookups under Admin, Lyrics.
- **0.6.0**: Wrapped, one small migration. A year opens on December 1,
  counted in `CDRACK_TIMEZONE`; who may see someone's Wrapped follows
  their stats setting.
- **0.5.0**: the phones' API. The first phone sync after the upgrade
  prepares the catalog for phones once, so it takes longer than later
  ones.
- **0.4.0**: the first start builds the stats from the listens logged so
  far (seconds to minutes).
- **0.2.0**: the server measures ReplayGain for the whole library in the
  background (hours, at the lowest CPU priority; progress on the library
  page).

## Commands

All through `docker compose exec cdrack-server-app cdrack-server ...`:
`user add <name> [--admin]`, `user reset <name>` (a new passphrase, signs
them out), `user list`, `library add <name> <folder>...`, `library list`,
`scan [<library>]`, and `report <folder>`, a structure-only summary of a
music folder (counts and field names, never titles or names).

## Troubleshooting

- **A scan fails with "reading folder /music: Permission denied"**: the
  server's user (`PUID:PGID`, default 1000) cannot read the music folder.
  Set them to the user your other music apps run as.
- **A scan fails with "has no audio files ... is the folder mounted?"**: the
  library folder came back empty while the catalog has tracks there. CDRack
  refuses to mark them missing; check the mount and scan again.
- **The server exits at start about `CDRACK_CACHE_DIR`**: the cache folder
  is missing or not writable by `PUID:PGID` (step 2).
- **Sign-in returns to the login page**: plain http with
  `CDRACK_COOKIE_SECURE` on. Use https, or set it `off` on a LAN.
- **Transcoded quality answers 503**: ffmpeg is not runnable; originals
  still play. The log says so at start.
- **Write to files says a folder does not take a write**: `/music` is
  still mounted `:ro`, or `PUID:PGID` cannot write the music folders.
- **A file is skipped: "changed on disk since the last scan"**: something
  else touched it. Scan the library, check the edit, write again.
- **"several names need ID3v2.4"**: the MP3 has an ID3v2.3 tag, which holds
  one artist; CDRack never upgrades a tag on its own. Keep one name, or
  leave the edit in CDRack.
