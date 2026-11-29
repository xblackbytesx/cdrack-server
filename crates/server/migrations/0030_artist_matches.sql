-- Which MusicBrainz artist each of a library's artists is (phase 6 step 1,
-- decisions 92 to 95). One row per library and artist (artists are one per
-- folded name). The ids reach the tracks only through the owner's
-- changesets; nothing here is written to files.
CREATE TABLE artist_matches (
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    artist_id bigint NOT NULL REFERENCES artists ON DELETE CASCADE,
    -- waiting: not looked up yet; files: the files carry the id;
    -- certain: one exact name with an album in common; review: the
    -- owner decides among candidates; owner: the owner picked; none: the
    -- owner said none of these; not_found: MusicBrainz knows no such name.
    state text NOT NULL CHECK (state IN ('waiting', 'files', 'certain', 'review', 'owner', 'none', 'not_found')),
    mbid text,
    candidates jsonb,
    -- The ids are staged into the owner's draft since the last change.
    staged boolean NOT NULL DEFAULT false,
    decided_by bigint REFERENCES users ON DELETE SET NULL,
    -- MusicBrainz's own name and sort name for the matched id (step 2),
    -- when they were fetched; what the owner declined ("Keep ours") or
    -- staged, so a suggestion shows once.
    mb_name text,
    mb_sort text,
    details_at timestamptz,
    kept_name text,
    kept_sort text,
    staged_name text,
    staged_sort text,
    error text,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (library_id, artist_id)
);
CREATE INDEX artist_matches_waiting ON artist_matches (updated_at) WHERE state = 'waiting';

-- MusicBrainz answers by request, so a second look costs nothing.
CREATE TABLE mb_cache (
    url text PRIMARY KEY,
    answer jsonb NOT NULL,
    fetched_at timestamptz NOT NULL DEFAULT now()
);
