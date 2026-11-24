-- Wrapped's "Save as playlist" (phase 5 step 2, decision 80): the playlist
-- made from a person's top songs of a year, so pressing again opens it.
-- Deleting the playlist forgets it; the button then makes a new one.
CREATE TABLE wrapped_playlists (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    year integer NOT NULL,
    playlist_id bigint NOT NULL REFERENCES playlists ON DELETE CASCADE,
    PRIMARY KEY (user_id, year)
);
