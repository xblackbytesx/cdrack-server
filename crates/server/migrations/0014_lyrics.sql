-- Lyrics (decision 11, phase 2 step 7). Embedded lyrics are read from the
-- tags as they are; this table holds the other sources, one row each:
-- `sidecar`: an .lrc file next to the audio (size and mtime to notice a
-- change); `lrclib`: what LRCLIB answered (no text: not found, ask again
-- after `retry_after`); `owner`: the owner's replacement (no text: the
-- owner removed the lyrics). Nothing here is written to files.
CREATE TABLE lyrics (
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    source text NOT NULL CHECK (source IN ('sidecar', 'lrclib', 'owner')),
    text text CHECK (length(text) <= 262144),
    sidecar_size bigint,
    sidecar_mtime bigint,
    retry_after timestamptz,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (track_id, source)
);
CREATE INDEX lyrics_lrclib_retry ON lyrics (retry_after) WHERE source = 'lrclib' AND text IS NULL;
