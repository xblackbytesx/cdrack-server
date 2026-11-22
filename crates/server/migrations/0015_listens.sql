-- The listen log (decisions 13, 44 and 45, phase 3 step 1). One row per
-- listen that met the rule, kept per account by the client's id. The
-- title, artists and album are kept as the catalog showed them, so stats
-- and Wrapped outlive a purge; the track link then goes empty.
CREATE TABLE listens (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    track_id bigint REFERENCES tracks ON DELETE SET NULL,
    album_id bigint REFERENCES albums ON DELETE SET NULL,
    client_id uuid NOT NULL,
    started_at timestamptz NOT NULL,
    played_ms integer NOT NULL CHECK (played_ms >= 0),
    source text NOT NULL CHECK (source IN ('web', 'android')),
    title text,
    artist text,
    album text,
    album_artist text,
    duration_ms integer,
    -- For the Last.fm sender (step 6): none until the account connects.
    scrobble text NOT NULL DEFAULT 'none' CHECK (scrobble IN ('none', 'pending', 'sent', 'failed', 'too_old')),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (user_id, client_id)
);
CREATE INDEX listens_user_time ON listens (user_id, started_at DESC);

-- Per account and track, kept by every new listen: browse and smart
-- playlists read these, never count the log at request time.
CREATE TABLE plays (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    count integer NOT NULL DEFAULT 0,
    last_played timestamptz NOT NULL,
    PRIMARY KEY (user_id, track_id)
);
