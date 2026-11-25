-- Cover files written beside the music (decision 85): "Write to files"
-- also saves an album's uploaded cover as cover.jpg or cover.png in each
-- folder holding its songs. Each file a batch creates, replaces or removes
-- gets a row holding what puts it back: the bytes before (none: the file
-- did not exist) and a hash of what was written (an undo refuses a file
-- changed since).
CREATE TABLE write_files (
    id bigserial PRIMARY KEY,
    batch_id bigint NOT NULL REFERENCES write_batches ON DELETE CASCADE,
    root_id bigint NOT NULL REFERENCES library_roots ON DELETE CASCADE,
    -- Relative to the root, as tracks' paths are.
    path text NOT NULL,
    -- write: the file now holds the cover; remove: an older cover file of
    -- another type, removed so one cover file remains.
    action text NOT NULL CHECK (action IN ('write', 'remove')),
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'done', 'failed', 'undone')),
    temp_path text,
    bytes_before bytea,
    sha256_after text,
    error text,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX write_files_batch ON write_files (batch_id);
CREATE INDEX write_files_pending ON write_files (state) WHERE state = 'pending';
