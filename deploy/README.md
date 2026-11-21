# Deploying CDRack

`docker-compose.yml` here runs the released image from ghcr.io behind
Traefik, with Postgres next to it. Phase 1 is in progress: the server
answers `/healthz`, runs its migrations and scans libraries; the rest
arrives step by step
(`docs/plan-phase-1.md`). Step 9 completes this guide.

## Files

1. Copy `docker-compose.yml` and `.env.example` into your stack directory.
2. `cp .env.example .env` and fill it in. Keep `POSTGRES_PASSWORD` and the
   password in `DATABASE_URL` the same.
3. Create the bind-mount directories:
   `mkdir -p "$DOCKER_ROOT/cdrack-server/database" "$DOCKER_ROOT/cdrack-server/cache"`
   and give the cache to uid 1000:
   `chown 1000:1000 "$DOCKER_ROOT/cdrack-server/cache"`.
4. `docker compose up -d`.

## Volumes

| Container path | Purpose | Mode |
|---|---|---|
| `/music` | your library (`CDRACK_MUSIC_DIR`) | read-only |
| `/cache` | transcodes (capped by `CDRACK_TRANSCODE_CACHE`), thumbnails | read-write, uid 1000 |
| Postgres data | catalog, users, playlists, listens | read-write |

The library stays read-only. CDRack never writes next to your originals;
everything it derives lives in `/cache`, which can be deleted at any time
(it is rebuilt on demand). Library roots on NFS are fine: scans are polled,
not watched.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `DATABASE_URL` | required | Postgres connection |
| `CDRACK_BIND` | `0.0.0.0:8080` | listen address |
| `CDRACK_CACHE_DIR` | `/cache` | derived files; must be writable or the server refuses to start |
| `CDRACK_ALLOW_FILE_WRITES` | `false` | allow writing tags back to files (phase 2); also needs a read-write mount |
| `CDRACK_SCAN_INTERVAL` | `1h` | how often every library is scanned: `30m`, `6h`, `1d` or `off` |
| `CDRACK_SCAN_WORKERS` | `4` | files read in parallel while scanning (1 to 64) |
| `CDRACK_COOKIE_SECURE` | `on` | `Secure` session cookie; `off` only for plain http on a LAN |
| `CDRACK_BEHIND_PROXY` | `off` | trust the right-most `X-Forwarded-For` (login throttling); `on` behind Traefik |
| `CDRACK_TRANSCODE_CACHE` | `20G` | how much the transcode cache may hold (`500M`, `20G`, `0` for no cap); least recently used go first |
| `CDRACK_TRANSCODE_JOBS` | `2` | ffmpeg encodes at a time |
| `CDRACK_FFMPEG` | `ffmpeg` | the ffmpeg binary (the image ships one) |
| `RUST_LOG` | `info` | log level |

Switches accept `on/off`, `true/false`, `1/0`, `yes/no`; anything else
stops the server with an error.

## First admin, libraries and scans

Create the first admin once; it prints a passphrase to sign in with
(change it under Settings):

```sh
docker compose exec cdrack-server-app cdrack-server user add yourname --admin
```

Then, in the web app under Libraries, create a library from the folder
your music is mounted at (`/music`), choose its owner and readers, and
press Scan now (or wait for the schedule). Accounts are made under
Accounts. The same works from the command line:

```sh
docker compose exec cdrack-server-app cdrack-server library add Music /music
docker compose exec cdrack-server-app cdrack-server scan Music
docker compose exec cdrack-server-app cdrack-server user reset someone   # a new passphrase
```

A folder must exist, be readable, and not overlap the cache or another
library. A scan that finds a library folder empty while the catalog has
tracks there stops with an error instead of marking them missing (check
the mount). `cdrack-server report /music` prints a structure-only summary
of a folder (counts and field names, no titles or names); it needs no
database.

## DNS and ports

Point `${SUBDOMAIN}.${DOMAIN}` at Traefik. The container listens on 8080
inside the `proxy` network; nothing is published on the host.

## Verify

```sh
docker compose ps                          # both healthy
curl -fsS https://music.example.com/healthz   # ok
docker compose logs cdrack-server-app | grep "writing to library files is off"
```

## Backups and upgrades

Back up the Postgres data (`pg_dump`, or the database directory with the
stack stopped). The cache needs no backup. To upgrade, set `CDRACK_VERSION`
(or keep `latest`), `docker compose pull && docker compose up -d`;
migrations run at start.
