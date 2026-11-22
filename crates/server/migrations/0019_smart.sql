-- Smart playlists (phase 3 step 5): rules compiled to SQL over tracks.
-- Genres in lower case, kept by a trigger (a generated column cannot use
-- an array cast), so a genre rule matches any capitalization without
-- unnesting every row.
ALTER TABLE tracks ADD COLUMN genre_keys text[] NOT NULL DEFAULT '{}';

CREATE FUNCTION tracks_genre_keys() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.genre_keys := ARRAY(SELECT lower(g) FROM unnest(NEW.genres) g);
    RETURN NEW;
END $$;

CREATE TRIGGER tracks_genre_keys BEFORE INSERT OR UPDATE OF genres ON tracks
    FOR EACH ROW EXECUTE FUNCTION tracks_genre_keys();

UPDATE tracks SET genre_keys = ARRAY(SELECT lower(g) FROM unnest(genres) g) WHERE genres <> '{}';

-- A narrow copy of what most rules read, so a smart playlist scans this
-- (about a ninth of the table at 200k tracks) instead of the wide rows.
-- Text rules (title, artist, album) still read the table.
CREATE INDEX tracks_smart ON tracks (library_id)
    INCLUDE (id, album_id, created_at, year, duration_ms, codec, genre_keys)
    WHERE missing_since IS NULL;
