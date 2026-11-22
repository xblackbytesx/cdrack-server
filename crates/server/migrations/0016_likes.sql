-- Likes (phase 3 step 2): a heart on a track or an album, per account.
-- They feed smart playlists and stats; nobody else sees them.
CREATE TABLE likes (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    track_id bigint REFERENCES tracks ON DELETE CASCADE,
    album_id bigint REFERENCES albums ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((track_id IS NULL) <> (album_id IS NULL))
);
CREATE UNIQUE INDEX likes_track ON likes (user_id, track_id) WHERE track_id IS NOT NULL;
CREATE UNIQUE INDEX likes_album ON likes (user_id, album_id) WHERE album_id IS NOT NULL;
CREATE INDEX likes_user_time ON likes (user_id, created_at DESC);
