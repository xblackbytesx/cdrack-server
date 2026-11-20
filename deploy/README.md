# Deploying CDRack

`docker-compose.yml` here runs the released image from ghcr.io behind
Traefik, with Postgres next to it. Phase 1 is in progress: the server
answers `/healthz` and runs its migrations; the rest arrives step by step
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
| `/cache` | transcodes, thumbnails, other derived files | read-write, uid 1000 |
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
| `RUST_LOG` | `info` | log level |

Switches accept `on/off`, `true/false`, `1/0`, `yes/no`; anything else
stops the server with an error.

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
