-- Browse and search (phase 1 step 6).
--
-- Search text is computed in Rust with core's fold (accents dropped,
-- lowercase), so search matches the same way grouping compares. Postgres
-- indexes it as a 'simple' tsvector for word prefixes. Typos are forgiven
-- by expanding each query word to near words from the library's
-- vocabulary (edit distance, fuzzystrmatch); results rank by trigram
-- similarity (pg_trgm). The scanner's regroup keeps all of it current.

CREATE EXTENSION IF NOT EXISTS pg_trgm;
CREATE EXTENSION IF NOT EXISTS fuzzystrmatch;

-- Every distinct word in a library's search text.
CREATE TABLE search_words (
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    word text NOT NULL,
    PRIMARY KEY (library_id, word)
);

ALTER TABLE tracks ADD COLUMN search_text text NOT NULL DEFAULT '';
ALTER TABLE tracks ADD COLUMN search_vec tsvector GENERATED ALWAYS AS (to_tsvector('simple', search_text)) STORED;
CREATE INDEX tracks_search_vec ON tracks USING gin (search_vec);

ALTER TABLE albums ADD COLUMN search_text text NOT NULL DEFAULT '';
ALTER TABLE albums ADD COLUMN search_vec tsvector GENERATED ALWAYS AS (to_tsvector('simple', search_text)) STORED;
-- Sort keys are folded already: byte order ("C") sorts them right and fast.
ALTER TABLE albums ADD COLUMN sort_title text COLLATE "C" NOT NULL DEFAULT '';
ALTER TABLE albums ADD COLUMN sort_artist text COLLATE "C" NOT NULL DEFAULT '';
ALTER TABLE albums ADD COLUMN track_count integer NOT NULL DEFAULT 0;
ALTER TABLE albums ADD COLUMN duration_ms bigint NOT NULL DEFAULT 0;
-- Codecs of the album's tracks ('flac', 'mp3'), for the format filter.
ALTER TABLE albums ADD COLUMN formats text[] NOT NULL DEFAULT '{}';
ALTER TABLE albums ADD COLUMN genres text[] NOT NULL DEFAULT '{}';
CREATE INDEX albums_search_vec ON albums USING gin (search_vec);
CREATE INDEX albums_added ON albums (added_at DESC, id DESC, library_id);
CREATE INDEX albums_sort_title ON albums (sort_title, id);
CREATE INDEX albums_sort_artist ON albums (sort_artist, year, sort_title);
CREATE INDEX albums_genres ON albums USING gin (genres);

ALTER TABLE artists ADD COLUMN search_text text NOT NULL DEFAULT '';
ALTER TABLE artists ADD COLUMN search_vec tsvector GENERATED ALWAYS AS (to_tsvector('simple', search_text)) STORED;
ALTER TABLE artists ADD COLUMN sort_key text COLLATE "C" NOT NULL DEFAULT '';
CREATE INDEX artists_search_vec ON artists USING gin (search_vec);
CREATE INDEX artists_sort ON artists (sort_key, id);

-- Album artists per library with their album count, rebuilt by every
-- scan's regroup: the artists page reads this instead of grouping albums.
CREATE TABLE library_artists (
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    artist_id bigint NOT NULL REFERENCES artists ON DELETE CASCADE,
    albums integer NOT NULL,
    PRIMARY KEY (library_id, artist_id)
);

-- The album page lists tracks by position; browse joins tracks to albums.
CREATE INDEX tracks_album_present ON tracks (album_id, album_disc, album_position) WHERE missing_since IS NULL;
