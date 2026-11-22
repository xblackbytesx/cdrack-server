-- Playlists (decisions 15, 46 and 47, phase 3 step 3). Manual now; smart
-- ones (step 5) keep their rules here too. Shared playlists come with
-- step 4: the scope and collaborative flag exist from the start, private
-- and read-only by default.
CREATE TABLE playlists (
    id bigserial PRIMARY KEY,
    owner_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    name text NOT NULL CHECK (length(trim(name)) BETWEEN 1 AND 100),
    description text CHECK (length(description) <= 1000),
    scope text NOT NULL DEFAULT 'private' CHECK (scope IN ('private', 'friends', 'everyone')),
    collaborative boolean NOT NULL DEFAULT false,
    kind text NOT NULL DEFAULT 'manual' CHECK (kind IN ('manual', 'smart')),
    rules jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX playlists_owner ON playlists (owner_id, updated_at DESC);

-- The entries, in order. A track may appear more than once; a purged
-- track leaves (decision 46). Positions are renumbered in one statement
-- when entries move, so the uniqueness is checked at commit.
CREATE TABLE playlist_tracks (
    id bigserial PRIMARY KEY,
    playlist_id bigint NOT NULL REFERENCES playlists ON DELETE CASCADE,
    position integer NOT NULL,
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    added_by bigint REFERENCES users ON DELETE SET NULL,
    added_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT playlist_position UNIQUE (playlist_id, position) DEFERRABLE INITIALLY DEFERRED
);
CREATE INDEX playlist_tracks_track ON playlist_tracks (track_id);
