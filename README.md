# CDRack

A self-hosted music server for the music collection you already have.
Gapless, in original quality, in the browser and on Android.

[![CI](https://github.com/xblackbytesx/cdrack-server/actions/workflows/ci.yml/badge.svg)](https://github.com/xblackbytesx/cdrack-server/actions/workflows/ci.yml)
[![Release](https://github.com/xblackbytesx/cdrack-server/actions/workflows/release.yml/badge.svg)](https://github.com/xblackbytesx/cdrack-server/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/xblackbytesx/cdrack-server?sort=semver)](https://github.com/xblackbytesx/cdrack-server/releases/latest)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Docker image](https://img.shields.io/badge/ghcr.io-cdrack--server-2496ED?logo=docker&logoColor=white)](https://github.com/xblackbytesx/cdrack-server/pkgs/container/cdrack-server)

![CDRack's home on a laptop and on a phone with the Android app: recently added albums, jump back in, and the song that is playing](docs/screenshots/hero.png)

CDRack scans your music folder, groups the songs into albums the way you
tagged them (multi-disc sets too) and plays them. The phone in the picture
runs the Android app, [cdrack](https://github.com/xblackbytesx/cdrack).

It's meant for you, your household and a few friends. Everyone signs in
with their own account, and nothing is public.

> **Bring your own rips.** CDRack plays the files you already have. Where
> they come from is up to you. We like buying CDs and ripping them
> ourselves, but you do you. CDRack itself has no store, doesn't download
> anything and doesn't share files outside your server.

## Why CDRack

A lot of music setups end up as a downloader, a wanted list and a hub for
a dozen other services at the same time. CDRack skips all of that. It
plays the collection you already have and helps you keep it tidy.

- **No downloading.** No wanted lists and no hooks into tools that fetch
  music for you. Recommendations point at albums you already own. An
  artist you don't have is a link to MusicBrainz, nothing more.
- **Playing and managing.** Gapless playback, albums the way you tagged
  them, and an editor that can write clean tags back into your files. You
  check every change first, and you can undo it.
- **Server and app go together.** The Android app runs the same Rust core
  and is built alongside the server. Browsing, playback, lyrics,
  playlists, recommendations and Wrapped work the same on both. The phone
  can also download music for offline use.
- **Easy to run.** Two containers. Outside services stay off until you
  turn them on.

## Highlights

<table>
<tr>
<td width="50%" valign="top">

**Gapless playback**<br>
Live albums and DJ mixes play straight through, FLAC and MP3 alike. We
tested it with a tone split across two tracks: no gap, no click.

</td>
<td width="50%" valign="top">

**Your files stay yours**<br>
The library is mounted read-only. Edits stay in CDRack until you decide
to write them into the files, and every write can be undone.

</td>
</tr>
<tr>
<td valign="top">

**A tag editor that asks first**<br>
Edit many albums at once, number tracks, fill in titles, match artists
with MusicBrainz. You see every change before it happens.

</td>
<td valign="top">

**Recommendations**<br>
Find albums on your own shelves by artists similar to what you've been
playing. Artists you don't own yet are optional and clearly marked.

</td>
</tr>
<tr>
<td valign="top">

**Wrapped**<br>
Every December, your year in music as a story of cards. Top artists,
songs and albums, when you listened, and the household together.

</td>
<td valign="top">

**Fast**<br>
Pages load in under 100 ms, even with 200,000 tracks. Search works as
you type and doesn't mind typos or missing accents.

</td>
</tr>
</table>

## Screenshots

<table>
  <tr>
    <td><img src="docs/screenshots/album-dark.png" alt="An album page: the cover's color washes the page and the player"></td>
    <td><img src="docs/screenshots/now-playing-dark.png" alt="Now playing: large art and what comes next"></td>
  </tr>
  <tr>
    <td align="center">An album</td>
    <td align="center">Now playing</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/recommendations-dark.png" alt="Recommendations on Home: albums you own by artists like the ones you play, and artists you don't have yet, marked as such"></td>
    <td><img src="docs/screenshots/wrapped-dark.png" alt="Wrapped: a year in music as a story of cards"></td>
  </tr>
  <tr>
    <td align="center">Recommendations</td>
    <td align="center">Wrapped</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/stats-dark.png" alt="Your stats: listening time per day, totals and top lists"></td>
    <td><img src="docs/screenshots/search-dark.png" alt="Search as you type"></td>
  </tr>
  <tr>
    <td align="center">Your stats</td>
    <td align="center">Search as you type</td>
  </tr>
</table>

There are more in the [screenshot gallery](docs/screenshots/README.md),
including the light theme and the phone.

## Features

**Listening**
- The player keeps going while you browse. Queue, play next, shuffle,
  repeat, media keys, lock screen and keyboard shortcuts.
- Each album's cover color tints the page and the player.
- Lyrics from your files, `.lrc` files or LRCLIB (optional). Synced lyrics
  follow the song, and you can tap a line to jump there.
- ReplayGain from your files, or measured in the background when they
  don't have it.
- Play the original files, or Opus 160 or MP3 320 to save data.

**Your library**
- Albums as you tagged them. Multi-disc sets are found from tags, folders
  like `CD1` or `Disc 2 - Live`, or the album title.
- Tracks are recognized by their audio, not their file name. Move, rename
  or retag files and their play history stays.
- Manage has a page per library for edits, issues (missing discs, split
  albums, re-ripped files), lyrics, ReplayGain, artists and writing to
  files. CDRack points out problems but never fixes them behind your back.
- Writing tags to files (FLAC and MP3) runs in the background with a
  progress bar, and you can undo it.
- Optional MusicBrainz matching for your artists. Sure matches go
  through, and you pick the rest.

**Discovering**
- "Because you play" shelves with albums you own by similar artists,
  using ListenBrainz's open data (optional).
- If you want, artists you don't have yet. They're marked "Not in your
  library", have no play button and link to MusicBrainz.
- Stats: listening time per day or month, the hours you listen most, top
  artists, albums and songs, and what's new to you. Private unless you
  share them with friends.
- Wrapped, which you can save as a playlist or share as an image.

**Together**
- Each library has one owner, and you choose who else can see it.
- Playlists made by hand or from rules (genre, decade, format, likes,
  plays, date added). Keep them private, share them, or edit them
  together.
- Add friends on the same server by their account name.
- Likes and listening history for each person, and Last.fm scrobbling if
  you want it.

**On your phone**
- Install the Android app with Obtainium and pair it with a code.
- Browse and search offline, gapless playback with ReplayGain, lock
  screen and headset buttons, synced lyrics, likes and playlists.
- Download albums, playlists and liked songs. What you play offline shows
  up in your history (and on Last.fm) once you're back online.

**Privacy and security**
- Local accounts with Argon2id. Nothing is visible without signing in.
- A strict content security policy. Nothing loads from other sites.
- LRCLIB, MusicBrainz, ListenBrainz and Last.fm are all off by default.
  The deploy guide says exactly what each one sends.

## Get started

You need two containers, CDRack and Postgres. There are two compose files
in [`deploy/`](deploy/):

- `docker-compose.yml` runs behind Traefik, with https on your own domain.
- `docker-compose.no-proxy.yml` runs on a port, for your home network or a
  VPN.

Other reverse proxies work too. The guide lists what they need to do.

```sh
cp .env.example .env        # fill it in: domain or port, music folder, database password
docker compose up -d
docker compose exec cdrack-server-app cdrack-server user add yourname --admin
```

Sign in with the passphrase it prints, then add a library and scan it.
The [deploy guide](deploy/README.md) has all the settings, plus phones,
backups and upgrades.

## Documentation

| | |
|---|---|
| [Deploy guide](deploy/README.md) | Install, configuration, reverse proxies, phones, upgrades, troubleshooting |
| [Contributing](CONTRIBUTING.md) | Running it locally, tests and lint, house rules |
| [AGENTS.md](AGENTS.md) | The architecture and every design decision, with the reasons |
| [API v1](docs/api-v1.md) | The API the phone app uses |
| [Phase plans](docs/plans/README.md) | How CDRack was built, phase by phase |
| [Demo library](demo/README.md) | How the screenshots are made |

## Develop

Everything runs in Docker, so you don't need Rust installed.

```sh
make dev                                  # hot-reload server + Postgres on :8080
make test                                 # all tests (Postgres integration included)
make lint                                 # rustfmt + clippy -D warnings, as CI
make report CDRACK_MUSIC_DIR=/path/music  # structure-only report of a music folder
make screenshots                          # the pictures in this README, from the demo library
```

It's Rust (axum, sqlx, askama) with htmx, a small player script without
dependencies, Postgres 17 and ffmpeg for transcoding.
[CONTRIBUTING.md](CONTRIBUTING.md) shows how to run it with demo music.

## About the demo library

The screenshots use a demo library made by [`demo/`](demo/). Every song is
a silent FLAC with the real album's tags and track lengths, so there's no
actual music in this repo. Album info comes from
[MusicBrainz](https://musicbrainz.org) and similar artists from
[ListenBrainz](https://listenbrainz.org), both CC0. Cover art is
downloaded from the [Cover Art Archive](https://coverartarchive.org) when
the screenshots are made. It isn't part of this repo and belongs to the
artists and labels. We just like these bands. None of them is affiliated
with CDRack.

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified CDRack for other
people, you have to offer them its source. Settings, About links to it.
