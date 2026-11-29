-- Recommendations (phase 6 step 4, decision 97). Similar artists by
-- MusicBrainz id, from ListenBrainz; a fact about the ids, shared by every
-- library. Fetched per id, refreshed after 30 days; a failed refresh keeps
-- the rows it had.
CREATE TABLE similar_artists (
    mbid text NOT NULL,
    similar_mbid text NOT NULL,
    name text NOT NULL,
    comment text,
    score bigint NOT NULL,
    PRIMARY KEY (mbid, similar_mbid)
);
CREATE INDEX similar_artists_similar ON similar_artists (similar_mbid);

CREATE TABLE similar_fetched (
    mbid text PRIMARY KEY,
    fetched_at timestamptz NOT NULL DEFAULT now(),
    error text
);

-- A person's opt-in: also suggest artists no library of theirs has.
ALTER TABLE users ADD COLUMN recommend_outside boolean NOT NULL DEFAULT false;
