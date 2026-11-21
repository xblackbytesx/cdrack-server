# Phase 2 plan: the owner fixes the library, the server fills the gaps

Goal: a library owner can correct their library's metadata in CDRack, in
batches, see exactly what changes before it applies, undo any change, and
write the result into the files when they choose. In the background the
server computes ReplayGain for every track and finds lyrics, which the
player uses and shows. Nothing reaches a file without the owner pressing
a button for it.

The contract is `AGENTS.md` (decisions 4 to 11, 21 and 23 cover this
phase); this plan does not override it.

## What the owner's library asks of this phase

From the report of 2026-11-21 (11790 files, 893 albums):

- 41 tracks without a title (shown by file name now), 49 albums with
  missing tracks, 3 with duplicate positions, 3 with unnumbered tracks,
  3 same-title groups whose disc numbers overlap.
- 1526 empty or zero disc numbers, 313 malformed MusicBrainz ids, album
  artist on only 56% of tracks (363 albums lean on the track artist).
- ReplayGain in only 4% (track) and 1% (album) of files: almost every
  track needs a computed value.
- Lyrics in 1%; 12 files with synced lyrics; no `.lrc` count yet (the
  walker does not list them; step 7 adds them to the report).
- Formats to write: FLAC 11210 (1149 with a leading ID3v2 tag), MP3 574
  (all with ID3v2, APE 43, ID3v1 429; ID3v2 blocks over both formats:
  2.3 1338, 2.4 385). M4A (6) is
  editable through the overlay but not written back in this phase.

## In scope

- The overlay and effective tags; changesets with a per-track diff,
  Apply, history and revert; batch editing; cover art per selection.
- The library's issues list linked to the editor, and helpers for the
  common fixes (numbering, disc numbers, titles from file names).
- Missing tracks: relink by hand and the explicit purge (decision 5).
- Write to files for FLAC and MP3, journaled, verified, undoable.
- The ReplayGain job (decision 10) and its use in the player.
- The lyrics job (decision 11) and lyrics in the now-playing panel.

## Out of scope (later phases)

Playlists, likes, listens, scrobbling, stats (phase 3); the Android API
(phase 4); writing MP4 and Ogg tags; MusicBrainz lookups or any other
automatic tagging (decision 9 allows only ReplayGain and lyrics).

## One refinement to decision 7

Decision 7 keys the overlay by track identity. Decision 5 was refined
after S1: two files with the same audio are two tracks (the report found
5 such pairs, for example the same master on an album and a compilation).
Keyed by identity, retitling the album copy would retitle the compilation
copy too. So the overlay is keyed by track id, which the scan ladder
already carries through moves, renames and retags; the intent of
decision 7 (edits survive a move) holds. Recorded in `AGENTS.md`
(decision 7, refined).

## Step 0: spikes (decide, then delete the spike code)

**Done 2026-11-21.** Outcomes are decisions 35 (S3) and 36 (S4) in
`AGENTS.md`. The owner agreed to both open points the same day: the
temporary file next to the original during a write, and Vorbis comments
winning over a leading ID3v2 tag in a FLAC. Spike code deleted.

**S3, writing tags safely (timebox 1 day).** lofty's format types as
decision 23 prescribes, on synthetic files shaped like the report: FLAC
with and without padding, with a leading ID3v2 tag, with 400 KB pictures;
MP3 with ID3v2.3, 2.4, an APE tail and an ID3v1 tail.

Pass criteria:
- Changing one field changes only that field: re-reading the raw tag bags
  shows every other key, value, order and picture as before.
- The audio bytes are identical, so the identity (decision 5) holds; the
  STREAMINFO MD5 and the MP3 payload hash are equal after the write.
- Values stored as separate entries (the probe splits ID3v2.4's
  NUL-separated lists, v0.1.1) are written back as one NUL-separated
  frame, and an untouched multi-value frame is byte-identical.
- A FLAC's leading ID3v2 tag survives untouched (lofty skips over it on
  write; prove it), and an ID3v2.3 file stays 2.3.
- How lofty writes when the new tags do not fit the padding: in place
  with the audio shifted, or a new file. Measure what a crash at the worst
  moment leaves behind (kill the process mid-write on a large file).

Decide from the result: either write in place only when the tags fit
the padding (and otherwise rewrite through a hidden temporary file in the
same folder, renamed over the original, which amends the invariant "no
derived file is created inside a library root" to "none is left behind"),
or another way the spike shows to be safe. The owner sees the decision
before step 5 is built.

**S4, ReplayGain in Rust (timebox half a day).** symphonia decodes, the
`ebur128` crate measures (decision 10).

Pass criteria:
- Integrated loudness within 0.1 LU and true peak within 0.1 dB of
  FFmpeg's `ebur128` filter on generated material (tones, noise, a sweep,
  silence, mono, 24/96), track and album.
- Decodes FLAC (16 and 24 bit, 44.1 to 96 kHz), MP3 and AAC in M4A.
- Speed on one core: files per minute for 16/44.1 FLAC and 24/96 FLAC,
  with true peak on and off, to size the job (the library is about 800
  hours of audio).

## Step 1: overlay and effective tags (core and schema)

**Done 2026-11-21** (decision 37). Covers moved to step 3, where uploads
exist.

- `cdrack-core`: `Overlay` as a field-level map. Each field is either not
  overridden, set to a value, or cleared (an explicit empty that hides the
  file's value). Fields: title, artists, album, album artist(s), track and
  disc numbers and totals, disc subtitle, date, original date, genres,
  compilation, the sort names, cover. `effective(bags, overlay)` merges;
  property tests: an empty overlay is the identity, overlay after overlay
  is the last write, clearing hides.
- Schema: `overlays (track_id, field, value jsonb, changeset_id)`.
- The scanner, regroup, search text, browse facts and the queue API read
  effective tags everywhere (one place builds a `Track`).
- Albums matched across a regroup by key, else by the largest share of
  the same tracks, so retitling an album keeps the album id.

## Step 2: changesets, apply, history, revert

**Done 2026-11-21** (decision 38). The service and its tests; the pages
come with the editor in step 3.

- `changesets (id, library_id, author, state draft|applied|reverted,
  created_at, applied_at, note)` and `changes (changeset_id, track_id,
  field, before, after)`, `before` being the effective value when the
  change was staged.
- Apply in one transaction: refuse (and show) any change whose track's
  effective value no longer equals `before` (someone else changed it, or
  the file was retagged), write the overlay, regroup the library.
- Revert is a new changeset that restores the earlier values, so history
  only grows. Only the library owner stages, applies and reverts
  (decision 6); admins who do not own the library see nothing to edit.

## Step 3: the editor

**Done 2026-11-21** (decision 39), covers included. Issues lists as a
place to select from come with step 4; embedding an uploaded cover in the
files is step 5's.

- Select tracks anywhere the owner sees them: an album (all, a disc, some
  tracks), search results, an issues list. A selection bar collects them
  across pages.
- The batch form shows each field once: the shared value, or "several
  values" that stays untouched unless typed over. Clearing is explicit.
- Helpers for the report's common fixes, each staged as ordinary changes:
  number tracks by order, set the disc number for a selection, fill
  titles from file names (the 41), copy the album artist from the track
  artist, set a cover for the selection.
- The diff page: per track, before and after per field, the album
  regrouping it causes ("2 albums become 1", "disc 2 appears"), then Apply.
- Covers uploaded by the owner are not derived data, so they live in the
  database (bytea, with the same size and pixel limits as scans); the
  thumbnails derived from them go to the cache as before.

## Step 4: issues and missing tracks

**Done 2026-11-21** (decision 40).

- The library page's issues become links into the editor with the
  album's tracks selected. Same-audio pairs and the 3 overlapping
  same-title groups get a compare view.
- Missing tracks: relink to a present file by hand (it keeps its history
  and overlay), or purge after a confirmation that names what goes with
  it. Purge is the only delete of a track.

## Step 5: write to files

**Done 2026-11-21** (decision 41), the leftover cleanup included.

Only with `CDRACK_ALLOW_FILE_WRITES=true` and a library folder that takes
a write (checked when the action runs; otherwise the button explains what
is missing). FLAC and MP3 only, as S3 settled.

- Select what to write: a track, an album, a changeset, or everything
  pending. A preview lists files and fields; then Write.
- Per file: journal the original tag blocks (`write_journal`: track,
  path, format, the bytes, size and mtime before, changeset), write the
  overlay's fields with lofty's format types (decision 23), re-read the raw
  tags and compare. Anything beyond the intended fields differs: restore
  from the journal, report it, stop the batch.
- After a good write: update the track's size, mtime and identity (so the
  next scan sees nothing to do), clear the overlay fields that the file
  now carries.
- Undo a write from the journal (the same verification in reverse).
- A 2.4-only field on an ID3v2.3 file is refused with the reason; making
  the file 2.4 is its own explicit choice (decision 23).
- Clean up leftover tags (the owner asked, 2026-11-21): every file keeps
  one tag, its own (Vorbis comments in a FLAC, ID3v2 in an MP3); the
  leftovers (an ID3v2 tag in front of a FLAC, APE and ID3v1 on an MP3) are
  compared with it field by field. The preview shows duplicates (removed),
  extras only a leftover has (copied into the own tag first), conflicts
  (the own tag wins unless the owner picks the leftover's value per
  field), and frames with no equivalent, named before they go. MP3Gain's
  `MP3GAIN_UNDO` (11 files) is kept unless its own checkbox is ticked: it
  is the only way to reverse MP3Gain's change to the audio. Same journal,
  verification and undo as every write.
- Before that, the report measures it: FLACs with a leading ID3v2 tag,
  and per field how many leftovers agree, add a value, or conflict with
  the file's own tag (counts only). Built 2026-11-21 (`core::leftovers`,
  shared with the cleanup).

## Step 6: the ReplayGain job

**Done 2026-11-21** (decision 42).

- A jobs table and one background runner: at most `CDRACK_JOB_WORKERS`
  (default 1, the NAS also serves music) decodes at a time, at low
  priority, resumable after a restart, progress on the library page.
- Per album (all discs, decision 21) and per track: ReplayGain 2.0 gain
  against -18 LUFS and the peak (true or sample peak, as S4 shows is
  affordable). Stored in `replay_gain` with the algorithm version; never
  in files unless written through step 5 (decision 9).
- Values in the files win; the owner may prefer computed ones per
  library. The player uses the effective values, so tracks without tags
  finally get gain.
- Runs for new and changed tracks after each scan, and on demand.

## Step 7: lyrics

**Done 2026-11-21** (decision 43). The owner edits lyrics on the track's
lyrics page (linked from the player), not in the batch editor.

- Local first: embedded lyrics (already read) and `.lrc` sidecars next to
  the audio file with the same name (the walker and the report pick them
  up).
- Then LRCLIB, only when an admin turns it on (off by default: it sends
  artist, title, album and duration to an outside service). One request
  per second, a plain `CDRack/<version>` user agent, results and "not
  found" stored with a retry after 30 days. Nothing is written to files
  (decision 11).
- The now-playing panel gets a lyrics view: synced lines follow playback
  and can be tapped to seek; plain lyrics scroll. The owner can replace or
  remove a track's lyrics in the editor.

## Step 8: release and hand-off

**Prepared 2026-11-21**: the version is 0.2.0; the deploy guide covers
writing to files, ReplayGain measuring and LRCLIB; privacybox's
`apps/cdrack` passes the new switches (`CDRACK_MUSIC_READ_ONLY`,
`CDRACK_ALLOW_FILE_WRITES`, `CDRACK_JOB_WORKERS`, `CDRACK_LRCLIB`), staged
for the owner. Waiting on the tag and the exit criteria below.

- `v0.2.0`, the operator guide's new section (writes: the read-write
  mount, the switch, the journal; the job worker setting; the LRCLIB
  switch), and the privacybox `apps/cdrack` env example.
- Exit criteria: the owner fixes the report's issues through the editor,
  writes a test album back and reverts it, ReplayGain covers the whole
  library, lyrics show for the albums that have them.
