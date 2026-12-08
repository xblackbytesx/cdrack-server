# Contributing to CDRack

Thanks for looking. CDRack is a small project with strong opinions, so a
short read first saves you work.

## Before you start

- **[AGENTS.md](AGENTS.md) is the contract.** Every numbered decision there
  says what was chosen and why. A change that goes against one starts as
  an issue that discusses the decision, not as a pull request.
- **Bigger features get a plan** in [docs/plans/](docs/plans/) before code,
  like the six phases did.
- **The phone app** lives in [cdrack](https://github.com/xblackbytesx/cdrack)
  and runs this repo's Rust core. A change to `/api/v1` or the
  `cdrack-core`, `cdrack-client` or `cdrack-ffi` crates touches both
  repos; [docs/api-v1.md](docs/api-v1.md) describes the API, which only
  grows.

## Run it

Everything runs in Docker; no Rust toolchain on your machine needed.

```sh
python3 demo/build_library.py             # demo music: silent FLACs with real tags
CDRACK_MUSIC_DIR=$PWD/demo/out/music make dev
```

`make dev` starts the server with hot reload and Postgres on
`http://localhost:8080`. Create an account in a second terminal, then sign
in, add a library with the folder `/music` and scan it:

```sh
docker compose -f docker/docker-compose-dev.yml exec cdrack-server \
  cargo run -q -p cdrack-server -- user add you --admin
```

Point `CDRACK_MUSIC_DIR` at your own music instead whenever you like; it is
mounted read-only. `make reset` wipes the dev database.

## Check it

```sh
make test     # every test, Postgres integration included
make lint     # rustfmt --check and clippy -D warnings, as CI
```

CI runs both on every push. Pages are checked in a real browser at 360 px
and 1280 px and up, in both themes: no content security policy
violations, no script errors, nothing wider than the screen.

## House rules

- **The music is sacred.** Nothing writes to a library outside the
  write-back action; derived files live in the cache.
- **Nothing leaves the server unasked.** Every outside service is a switch,
  off by default, and the deploy guide says what it sends.
- **No outside assets.** No CDNs, fonts or scripts from elsewhere; the
  content security policy refuses them anyway.
- **Every page under 100 ms at 200,000 tracks.** `tests/perf_pg.rs` checks.
- **Writing:** American English, plain sentences, no em dashes.
- **New decisions** go into AGENTS.md with the date and the reason, in the
  same pull request as the code.

## License

By contributing you agree that your work is released under the
[AGPL-3.0-or-later](LICENSE), like the rest of CDRack.
