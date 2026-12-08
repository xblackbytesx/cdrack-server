# CDRack server. Every target runs through docker compose; no host toolchain.
#
# Three compose files, three jobs:
#   docker/docker-compose-dev.yml    development + tests (bacon, Postgres)
#   docker/docker-compose-build.yml  build the production image LOCALLY and smoke-test it
#   deploy/docker-compose.yml        production example: released registry image behind Traefik
#                                    (deploy/docker-compose.no-proxy.yml: the same on a host port)
# On GitHub, .github/workflows/ci.yml runs on every push; a vX.Y.Z tag runs
# release.yml, which publishes the image to ghcr.io.
#
# Development
#   make dev           dev stack (bacon hot-reload + Postgres) in the foreground
#   make reset         wipe the dev database, restart dev
#   make test          full test suite (core + Postgres integration)
#   make lint          rustfmt --check + clippy -D warnings (same gate as CI)
#   make fmt           rustfmt
#   make report        structure-only report of CDRACK_MUSIC_DIR (absolute path), read-only
#   make android-core  cdrack-ffi for Android + Kotlin bindings into dist/ (the app's input)
#
# Local production-image smoke test (reads ./.env)
#   make image         build cdrack-server:local from docker/Dockerfile
#   make up / down     start / stop it with Postgres on ${PORT:-8080}
#   make first-run     once: an admin (prints its passphrase), a library of /music, a scan
#   make logs
#
# README pictures
#   make screenshots   demo library (demo/), web shots, the app's phone (with
#                      ../cdrack beside this repo) and the hero -> docs/screenshots/

DEV_COMPOSE   = docker compose -f docker/docker-compose-dev.yml
LOCAL_COMPOSE = docker compose --env-file .env -f docker/docker-compose-build.yml
DEV_RUN       = $(DEV_COMPOSE) run --rm --build cdrack-server
SHOTS_COMPOSE = HOST_UID=$$(id -u) HOST_GID=$$(id -g) docker compose -f docker/docker-compose-screenshots.yml

.PHONY: dev reset test lint fmt report android-core image up down first-run logs screenshots

dev:
	$(DEV_COMPOSE) up --build

reset:
	@printf "This wipes the DEV database. Continue? [y/N] " && read a && [ "$$a" = "y" ]
	$(DEV_COMPOSE) down -v
	$(DEV_COMPOSE) up --build

test:
	$(DEV_RUN) cargo test --workspace --release

android-core:
	$(DEV_COMPOSE) --profile android run --rm --build android-core

lint:
	$(DEV_RUN) sh -c 'cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings'

fmt:
	$(DEV_RUN) cargo fmt --all

report:
	@[ -n "$(CDRACK_MUSIC_DIR)" ] || { echo "usage: make report CDRACK_MUSIC_DIR=/absolute/path/to/music"; exit 1; }
	CDRACK_MUSIC_DIR=$(CDRACK_MUSIC_DIR) $(DEV_RUN) cargo run --release -q -p cdrack-server -- report /music

image:
	$(LOCAL_COMPOSE) build

up:
	@# Made as you, before Docker would make them as root: the server runs as
	@# uid 1000 and refuses to start without a writable cache.
	mkdir -p data/cache data/music
	$(LOCAL_COMPOSE) up --build -d

down:
	$(DEV_COMPOSE) down
	$(LOCAL_COMPOSE) down

# Once, after the first `make up`: an admin named $(ADMIN), a library
# "Music" of /music, and a first scan. Owners are set on the admin pages.
ADMIN ?= admin
first-run:
	docker exec cdrack-server-local cdrack-server user add $(ADMIN) --admin
	docker exec cdrack-server-local cdrack-server library add Music /music
	docker exec cdrack-server-local cdrack-server scan
	@echo "Sign in at http://localhost:$${PORT:-8080} as $(ADMIN); Admin, Libraries, Music: make $(ADMIN) the owner."

logs:
	$(LOCAL_COMPOSE) logs -f cdrack-server

# Covers are fetched once into demo/.cache. The phone needs the app repo
# beside this one (../cdrack); without it the committed phone-home.png is used.
screenshots:
	$(SHOTS_COMPOSE) run --rm --build --no-deps shooter python demo/build_library.py
	$(SHOTS_COMPOSE) up -d --build --wait cdrack
	$(SHOTS_COMPOSE) run --rm shooter python demo/screenshots.py all || { $(SHOTS_COMPOSE) down -v; exit 1; }
	$(SHOTS_COMPOSE) down -v
	if [ -d ../cdrack ]; then $(MAKE) -C ../cdrack showcase && cp demo/out/phone/phone-home.png docs/screenshots/phone-home.png; fi
	$(SHOTS_COMPOSE) run --rm --no-deps shooter python demo/screenshots.py hero
