# Phase 5 plan: Wrapped

Goal: once a year each member of the household gets their own Wrapped, a
short story of what they listened to: how long, who and what most, what
was new, when they listen, what they played front to back. It opens on
the web and in the app, it is theirs (the stats scope decides who else
may see it), and it ends with their top songs ready to play.

The contract is `AGENTS.md` (decisions 13, 14, 17, 44, 45, 47, 49 and 56
cover this phase); this plan does not override it. The app's side lives
in `/workspace/cdrack` with its own `AGENTS.md`.

## In scope

- The numbers: one computation per person and calendar year, from the
  listen log and the stats rollups (decision 56), in `CDRACK_TIMEZONE`.
- The web story: `/wrapped/{year}`, a sequence of full-screen cards with
  tap, swipe and keyboard navigation, and the same content as one plain
  page.
- The phone: the same cards in the app, from one JSON contract.
- Availability: when a year opens, a banner on home (web and app).
- "Save as playlist": the year's top songs as a private manual playlist.
- Whatever the owner's answers add (below): a summary image, a household
  card.

## Out of scope

Public links of any kind (never, decision 14). Imports of older history
(decision 49). Weekly or monthly recaps (the dashboard covers periods).
Music playing behind the cards. A rule editor for what Wrapped shows.

## Caveat: 2026 is short

The listen log started fresh on 2026-11-22 (decision 49), so the 2026
Wrapped covers about six weeks. It shows what is there; the minimum below
decides whether a person gets one at all.

## Decisions to settle in step 0

1. **A year is a calendar year in `CDRACK_TIMEZONE`**, as the dashboard's
   years (decision 56). Computed on request from the log and the
   rollups, not stored: a late phone batch (decision 45) or a purge shows
   up at once, and there is no second copy of anyone's listening. Names
   come from the log's snapshots (decision 45); links, covers and play
   buttons only where the viewer may read the library.
2. **A minimum.** A year with fewer than 50 listens or less than 3 hours
   gets "not enough listening yet" instead of a Wrapped (the cards need
   five of each top list to read as a story).
3. **The cards.** In order, each skipped when its data is too thin:
   1. Listening time (the hero figure), with listens and days listened.
   2. Top artist: hours, share of the year, their most played song.
   3. Top 5 artists, then top 5 songs (by plays), then top 5 albums.
   4. Top genres by time (the catalog's genres of linked tracks; a
      purged track has none).
   5. New this year: artists first heard this year, the biggest one.
   6. When you listen: hours of the day as a clock-shaped chart, and a
      name for the pattern (early bird, daytime, evening, night owl)
      from where most listening falls.
   7. The biggest day, the longest streak of days, the song on repeat
      (most plays in one day).
   8. Front to back: albums heard whole (decision 56's rule), the most
      finished one.
   9. Where: web against phone (the log's `source`).
   10. Compared to last year, when there is one (time, new artists).
   11. The summary: the hero figure and the top fives on one card, and
       "Save as playlist".
   Charts follow the dataviz method as the dashboard's (SVG on the
   server, design system tokens, decision 49); colors come from the top
   albums' accents (decision 17), checked for contrast in both themes.
4. **Who sees it.** Your own always; someone else's when their stats
   scope lets you see their dashboard (decision 47), otherwise not
   found. No new setting.
5. **Motion.** Cards change with a short slide and the figures count up;
   with reduced motion, a plain cut and final figures. Every card is
   reachable without animation and readable by a screen reader; the
   plain page has everything.
6. **One contract.** `cdrack-core::api::Wrapped`, serialized as
   `/api/v1/wrapped/{year}` for the phone and rendered by the web's
   templates; the app draws the cards in Compose (no web view).

## Step 0: settle the decisions above

**Settled 2026-11-24** (decisions 74 to 80) with the owner's answers
below, all four as recommended.

Record them in `AGENTS.md` as decisions 74 onward, with the owner's
answers to the questions at the end.

## Step 1: the numbers (server)

- `wrapped.rs`: `wrapped(pool, viewer, owner, year)` returning the
  contract type, or "not enough", or not found (scope).
- Reads: the rollups for days, hours and totals; the log through the
  covering index for the year's tops, streak, biggest day, repeat song
  and new artists; the catalog for genres.
- Tests against the real database: every card's figures on a made-up
  year, the minimum, the timezone edge (a listen at 23:30 on 31
  December), scope, a purged track, a late batch.
- Speed: on `perf_pg`'s data (four people, three years) under 500 ms per
  year; if not, a rollup per year in a new migration.
- Built 2026-11-24 (decision 81): `wrapped.rs`, the contract in
  `cdrack-core::api`, `wrapped_pg.rs`; 156 to 168 ms per person-year on
  `perf_pg`, so no new rollup.

## Step 2: the web story

- `/wrapped` (the latest year that has one) and `/wrapped/{year}`.
- Cards full screen; tap or click right and left halves, swipe, arrow
  keys and space; a progress bar; Escape leaves. The plain page under
  `/wrapped/{year}?all` and as the fallback without JavaScript.
- Home shows a banner from the day the year opens (question 1) until
  the end of January; the stats page links every year's Wrapped.
- "Save as playlist": a private manual playlist "Top songs {year}", made
  once; pressing again opens it.
- Checked in headless Chromium at 360 and 1280 px, both themes, reduced
  motion, keyboard only.
- Built 2026-11-24 (decision 82); "Save as playlist" takes the top 50
  songs, not only the card's five.

## Step 3: the extras the owner chose

- The summary image (question 3), the household card (question 4).
- Built 2026-11-24 (decision 83).

## Step 4: the phone

- `GET /api/v1/wrapped/{year}` (and `/api/v1/wrapped` for the years
  available); `cdrack-client` and `cdrack-ffi` pass it through (no store:
  it needs the server, and offline says so).
- The app: a home card while a year is open, the cards with the same
  navigation (tap, swipe, TalkBack), the summary's share sheet if
  question 3 says so, "Save as playlist".
- Screenshot tests at phone and tablet sizes, both themes, large font.
- Built 2026-11-24 (decision 84, app decision A25).

## Step 5: release and hand-off

- Server 0.6.0, app 0.2.0 (`cdrackCoreRef` to `v0.6.0`); docs, the
  deploy note, privacybox's `docs/cdrack.md` if anything changes there.
- Prepared 2026-11-25: version 0.6.0, the deploy guide's upgrade note and
  `CDRACK_TIMEZONE` row, the README, the app at 0.2.0 pinned to
  `v0.6.0`, privacybox's `TIMEZONE` sentence (staged). The tags (server
  first) and the exit criteria are the owner's.
- Exit criteria (the owner's): everyone in the household opens their
  2026 Wrapped on the web and the phone, the figures match the
  dashboard's year, and nobody sees someone else's without that
  person's scope allowing it.

## Questions for the owner

1. **When does a year open?** Recommended: from 1 December, counting 1
   January to today, and it keeps updating through 31 December (so the
   final version includes December). The alternative: only from 1
   January, the year complete.
2. **On the phone too?** Recommended: yes, native cards in the app
   (decision 6 above). The alternative: web only, the app links to it
   (the browser then needs its own sign-in).
3. **A summary image to share yourself?** Recommended: yes, a PNG of the
   summary card made on the server (the `resvg` crate, pure Rust), a
   download on the web and the share sheet on the phone. Nothing is
   published; you decide where it goes. The alternative: nothing leaves
   CDRack.
4. **A household card?** Recommended: yes, "Together": the household's
   total time, the artist you all played, and your listening twin (the
   friend whose top artists overlap yours most), counting only friends
   whose stats scope lets you see them. The alternative: Wrapped stays
   strictly personal.
5. **The top songs playlist:** recommended a button ("Save as
   playlist"), not made automatically for everyone.

## The owner's answers (2026-11-24)

1. A year opens on 1 December and keeps updating through 31 December.
2. On the phone too, native cards in the app.
3. Yes, a PNG summary to share yourself (resvg on the server).
4. Yes, the household "Together" card, within the stats scopes.
5. (Not asked separately) "Save as playlist" is a button.
