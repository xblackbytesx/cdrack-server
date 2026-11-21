-- Writing to files (decision 8, phase 2 step 5). A batch is one press of
-- Write; each file written gets a journal row holding what is needed to
-- put it back: the original tag region's bytes (FLAC: everything before
-- the audio frames; MP3: the leading ID3v2 tag), its size and mtime, the
-- tags as read, and the overlay fields the write cleared.
CREATE TABLE write_batches (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    author_id bigint REFERENCES users ON DELETE SET NULL,
    -- What was asked for: `all`, `changeset:<id>`, `album:<id>`.
    scope text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    undone_at timestamptz
);
CREATE INDEX write_batches_library ON write_batches (library_id, id DESC);

CREATE TABLE write_journal (
    id bigserial PRIMARY KEY,
    batch_id bigint NOT NULL REFERENCES write_batches ON DELETE CASCADE,
    track_id bigint REFERENCES tracks ON DELETE SET NULL,
    root_id bigint NOT NULL REFERENCES library_roots ON DELETE CASCADE,
    path text NOT NULL,
    container text NOT NULL,
    -- pending: about to replace the file; written; failed (the original
    -- stayed or was put back); undone.
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'written', 'failed', 'undone')),
    -- The hidden temporary file a pending write uses, removed at the next
    -- start if a crash left it.
    temp_path text,
    head_before bytea NOT NULL,
    size_before bigint NOT NULL,
    mtime_before bigint NOT NULL,
    tags_before jsonb NOT NULL,
    fields text[] NOT NULL,
    head_after_sha256 text,
    size_after bigint,
    mtime_after bigint,
    -- Overlay rows the write made redundant: [{"field": ..., "value": ...}].
    overlay_cleared jsonb NOT NULL DEFAULT '[]'::jsonb,
    error text,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX write_journal_batch ON write_journal (batch_id);
CREATE INDEX write_journal_pending ON write_journal (state) WHERE state = 'pending';
