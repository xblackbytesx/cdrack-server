# CDRack

Your CD collection, self-hosted, with a player that has a strong, opinionated
design of its own. CDRack scans the music you ripped and tagged yourself,
groups it into albums the way you meant (multi-disc included), and plays it
gaplessly in its original quality, in the browser and on Android. For a
household and its friends; nothing is ever public.

[![CI](https://github.com/xblackbytesx/cdrack-server/actions/workflows/ci.yml/badge.svg)](https://github.com/xblackbytesx/cdrack-server/actions/workflows/ci.yml)
[![Release](https://github.com/xblackbytesx/cdrack-server/actions/workflows/release.yml/badge.svg)](https://github.com/xblackbytesx/cdrack-server/actions/workflows/release.yml)
[![Latest release](https://img.shields.io/github/v/release/xblackbytesx/cdrack-server?sort=semver)](https://github.com/xblackbytesx/cdrack-server/releases/latest)
[![License: AGPL v3](https://img.shields.io/badge/License-AGPL_v3-blue.svg)](LICENSE)
[![Docker image](https://img.shields.io/badge/ghcr.io-cdrack--server-2496ED?logo=docker&logoColor=white)](https://github.com/xblackbytesx/cdrack-server/pkgs/container/cdrack-server)

![CDRack's home on a laptop and on a phone with the Android app: recently added albums, jump back in, and the song that is playing](docs/screenshots/hero.png)

The phone runs the Android app, [cdrack](https://github.com/xblackbytesx/cdrack).

> **Bring your own rips.** CDRack plays music you own: rip your CDs (and
> keep buying them). It has no store, no downloads from elsewhere, and no
> way to share files outside your server.

## What it does

- **Plays gaplessly, sample-exact.** Live albums and DJ mixes flow on,
  FLAC and MP3 alike (MP3s by their LAME gapless header). Measured, not
  hoped: a sweep split across two tracks plays with no gap and no click.
- **Your originals are never touched unless you say so.** The library is
  mounted read-only; covers, transcodes and everything else CDRack derives
  live in a cache. Edits stay in CDRack until the owner writes them into
  the files, which the operator has to allow; every write is checked first
  and can be undone.
- **Albums the way you tagged them.** Multi-disc albums from tags, disc
  folders (`CD1`, `Disc 2 - Live`) or title suffixes; disc subtitles;
  compilations. Albums that need a look (a missing disc, a duplicate track
  number) are listed for the owner, never "fixed" silently.
- **Tracks are recognized by their audio**, not their path: move, rename or
  retag files and every track keeps its history.
- **A metadata editor that asks first.** Select tracks across albums and
  search, edit fields in one go (or let helpers number tracks, fill titles
  from file names, copy album artists), upload a cover, and review every
  change, including what happens to albums, before you apply it. Every
  change is kept and can be reverted. Everything an owner does lives under
  Manage, one page per library: an overview of what needs you, then
  edits, issues (missing discs, split albums, re-ripped files), lyrics,
  ReplayGain and writing to files.
- **Writes to files only when you say so**, FLAC and MP3, only their own
  tag, checked in memory before the disk is touched, journaled and
  undoable to the exact original bytes. A cleanup folds leftover tags
  (ID3v1, APE, ID3v2 in front of a FLAC) into each file's own tag.
- **ReplayGain for everything**, measured in the background (EBU R128,
  true peak) for tracks that have none; your files' values win.
- **Lyrics** from your files and `.lrc` files, optionally from LRCLIB;
  synced lyrics follow the music in the player and jump on a tap. Owners
  and admins can look a song up by hand from the player (web or phone),
  ask for synced lyrics where only plain ones exist, and pick another
  match when LRCLIB guessed wrong.
- **Your artists, matched with MusicBrainz** (optional): certain matches by
  name and a shared album, the rest for you to pick, the ids kept in CDRack
  until you write them into your files; spelling and sort names that
  differ are offered, never applied by themselves.
- **Recommendations** (optional): "Because you play" shelves of albums you
  own by similar artists, from ListenBrainz's open data, and, for whoever
  wants them, artists you don't have yet, clearly labeled and never
  playable.
- **A player that keeps playing while you browse**: queue, play next,
  shuffle, repeat, media keys and lock screen, keyboard shortcuts, and
  each album's color washing the page and the player.
- **Search as you type** that ignores accents and forgives typos.
- **Libraries, owners and readers.** An admin creates libraries; one owner
  per library, read access per person (the kids see what you share).
- **Playlists, made by hand or by rules.** Drag to reorder, add from
  anywhere; smart playlists by genre, decade, format, likes, plays or
  when added, with a live preview. Keep them private or share them with
  friends, read only or to edit together.
- **Likes and a listening history** per person: what you played, when,
  and how far.
- **Your stats**: listening time per day or month, the hours of the week
  you listen, top artists, albums and songs, what is new to you and the
  albums you played front to back. Just yours unless you open them to
  friends.
- **Friends** are other people on your server: ask by account name,
  they accept.
- **Last.fm scrobbling** per person, opt in, sent in the background and
  retried when Last.fm is down (up to its 14-day limit).
- **Quality per person:** original, or Opus 160 / MP3 320 to save data,
  transcoded on the fly and cached. ReplayGain per track or album.
- **Fast on big collections:** every page under 100 ms at 200,000 tracks.
- **Safe by default:** local accounts with Argon2id, a strict content
  security policy, nothing loaded from elsewhere, and no page reachable
  without signing in.
- **An Android app** ([cdrack](https://github.com/xblackbytesx/cdrack),
  installs with Obtainium): pair with a code, browse and search your
  libraries, gapless playback with ReplayGain, lock screen and headset
  buttons, synced lyrics, likes and playlist editing. Albums, playlists
  and liked songs download for offline use; listens made offline reach
  the log (and Last.fm) later.
- **Wrapped, once a year:** from December 1, each person's year as a
  story of cards on the web and the phone (top artists, songs, albums
  and genres, when and how they listened, the household together),
  saved as a playlist or shared as an image of their own figures.

Maybe later: a Subsonic door for other players, ListenBrainz.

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
    <td><img src="docs/screenshots/stats-dark.png" alt="Your stats: listening time per day, totals and top lists"></td>
    <td><img src="docs/screenshots/search-dark.png" alt="Search as you type"></td>
  </tr>
  <tr>
    <td align="center">Your stats</td>
    <td align="center">Search as you type</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/home-light.png" alt="Home in the light theme"></td>
    <td><img src="docs/screenshots/album-light.png" alt="An album in the light theme"></td>
  </tr>
  <tr>
    <td align="center">Light theme</td>
    <td align="center">An album, light</td>
  </tr>
</table>

## Deploy

The released image runs behind Traefik with Postgres next to it; see
[deploy/README.md](deploy/README.md). In short: mount your music
read-only, `docker compose up -d`, create the first admin with
`cdrack-server user add yourname --admin`, sign in and add a library.

## Develop

Everything runs through Docker; no host toolchain needed.

```sh
make dev                                  # hot-reload server + Postgres on :8080
make test                                 # all tests (Postgres integration included)
make lint                                 # rustfmt + clippy -D warnings, as CI
make report CDRACK_MUSIC_DIR=/path/music  # structure-only report of a music folder
make screenshots                          # the pictures in this README, from the demo library
```

Rust (axum, sqlx, askama) with htmx and a small, dependency-free player
script; Postgres 17; ffmpeg for transcodes. How it is built and why is in
[AGENTS.md](AGENTS.md), the contract every change follows; the plan is in
[docs/](docs/).

## About the demo library

The screenshots show a demo library built by [`demo/`](demo/): every song
is a silent FLAC carrying the real album's tags and track lengths, so no
music is included or shared. Album facts come from
[MusicBrainz](https://musicbrainz.org) (CC0); cover art is fetched from the
[Cover Art Archive](https://coverartarchive.org) when the pictures are made,
is not part of this repository's code, and belongs to its respective
artists and labels. The bands are simply ones we like; none of them is
affiliated with or endorses CDRack.

## License

[AGPL-3.0-or-later](LICENSE). If you run a modified CDRack for other
people, offer them its source (Settings, About links to it).
