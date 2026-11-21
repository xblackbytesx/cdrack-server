-- Computed ReplayGain (decisions 9, 10 and 36, phase 2 step 6): measured
-- per album (all discs) and per track, kept here, never in the files
-- unless written through the write-back action.
CREATE TABLE replay_gain (
    track_id bigint PRIMARY KEY REFERENCES tracks ON DELETE CASCADE,
    -- The audio measured; a different identity means measure again.
    identity text NOT NULL,
    -- dB against -18 LUFS; peaks linear (true peak). Null when the track
    -- could not be measured (`error` says why) or is silent.
    track_gain real,
    track_peak real,
    album_id bigint,
    album_gain real,
    album_peak real,
    -- The album's present tracks when measured: another set means the
    -- album gain is stale.
    album_tracks bigint[] NOT NULL,
    algorithm text NOT NULL,
    error text,
    measured_at timestamptz NOT NULL DEFAULT now()
);

-- Background work, one album per job; resumable: a restart puts running
-- jobs back in the queue.
CREATE TABLE jobs (
    id bigserial PRIMARY KEY,
    kind text NOT NULL CHECK (kind IN ('replaygain')),
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    album_id bigint NOT NULL,
    state text NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'running', 'done', 'failed')),
    error text,
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    finished_at timestamptz
);
CREATE UNIQUE INDEX jobs_open ON jobs (kind, album_id) WHERE state IN ('queued', 'running');
CREATE INDEX jobs_queue ON jobs (state, id) WHERE state = 'queued';

-- Which values the player uses when a file has its own: the file's
-- (default, decision 9) or the computed ones.
ALTER TABLE libraries ADD COLUMN replay_gain_source text NOT NULL DEFAULT 'files'
    CHECK (replay_gain_source IN ('files', 'computed'));
