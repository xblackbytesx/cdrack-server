-- Write runs (decision 99): writing to files, the leftover cleanup and an
-- undo run in the background, not in the request, and commit as they go.
-- A run belongs to the batch it writes (or undoes); the page polls its
-- progress, and its outcome is kept for the page to show when it ends.
CREATE TABLE write_runs (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    batch_id bigint NOT NULL REFERENCES write_batches ON DELETE CASCADE,
    undo boolean NOT NULL DEFAULT false,
    -- Songs to go through; NULL when not known up front (lyrics files).
    total integer,
    -- Songs gone through so far (written, skipped or refused).
    done integer NOT NULL DEFAULT 0,
    -- The owner pressed Stop: the run ends after the part in hand.
    stop_requested boolean NOT NULL DEFAULT false,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    -- The outcome as the page shows it, once finished.
    outcome jsonb
);
CREATE INDEX write_runs_library ON write_runs (library_id, id DESC);
CREATE INDEX write_runs_running ON write_runs (library_id) WHERE finished_at IS NULL;
