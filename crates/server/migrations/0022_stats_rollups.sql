-- Stats rollups (phase 3 step 7). perf_pg showed a few years of one
-- household's listens read raw take seconds for "all time": the plan's
-- "rollups only if the test says so". Everything here is kept by triggers
-- on listens, so every way a listen arrives (the web player, Android's
-- offline batches) counts.

-- The time zone the local times and day rollups were made in
-- (`CDRACK_TIMEZONE`); a change rebuilds them (`stats_use_timezone`).
CREATE TABLE stats_settings (
    id integer PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    timezone text NOT NULL DEFAULT 'UTC'
);
INSERT INTO stats_settings DEFAULT VALUES;

-- Per listen: local time, grouping keys, and whether it finished an album
-- front to back (its position in a run through the album, 0 when none).
ALTER TABLE listens ADD COLUMN local_at timestamp;
ALTER TABLE listens ADD COLUMN artist_key text;
ALTER TABLE listens ADD COLUMN song_key text;
ALTER TABLE listens ADD COLUMN album_key text;
ALTER TABLE listens ADD COLUMN run_pos integer NOT NULL DEFAULT 0;
ALTER TABLE listens ADD COLUMN album_done boolean NOT NULL DEFAULT false;

-- When each person first heard each artist and song ("new this period").
CREATE TABLE listen_firsts (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('artist', 'song')),
    key text NOT NULL,
    first_at timestamptz NOT NULL,
    PRIMARY KEY (user_id, kind, key)
);
CREATE INDEX listen_firsts_when ON listen_firsts (user_id, kind, first_at);

-- Listening per local day (day buckets, month buckets, days active).
CREATE TABLE stats_days (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    day date NOT NULL,
    plays integer NOT NULL,
    ms bigint NOT NULL,
    PRIMARY KEY (user_id, day)
);

-- All time, per hour of the week (local).
CREATE TABLE stats_hours (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    dow smallint NOT NULL,
    hour smallint NOT NULL,
    ms bigint NOT NULL,
    PRIMARY KEY (user_id, dow, hour)
);

-- All time, per artist, album and song: the tops without reading the log.
-- The label is the latest one seen.
CREATE TABLE stats_totals (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN ('artist', 'album', 'song')),
    key text NOT NULL,
    label text NOT NULL,
    sub text,
    ref bigint,
    plays integer NOT NULL,
    ms bigint NOT NULL,
    PRIMARY KEY (user_id, kind, key)
);
CREATE INDEX stats_totals_plays ON stats_totals (user_id, kind, plays DESC, ms DESC);
CREATE INDEX stats_totals_ms ON stats_totals (user_id, kind, ms DESC, plays DESC);

CREATE FUNCTION listens_stats_before() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    alb bigint;
    n bigint;
    total bigint;
    prev_album bigint;
    prev_pos integer;
BEGIN
    NEW.local_at := NEW.started_at AT TIME ZONE (SELECT timezone FROM stats_settings);
    NEW.artist_key := lower(NEW.artist);
    NEW.song_key := coalesce(NEW.track_id::text, lower(coalesce(NEW.title, '')) || '|' || lower(coalesce(NEW.artist, '')));
    NEW.album_key := CASE WHEN NEW.album_id IS NOT NULL THEN NEW.album_id::text
        WHEN NEW.album IS NOT NULL THEN 'n:' || lower(NEW.album) || '|' || lower(coalesce(NEW.album_artist, NEW.artist, '')) END;
    NEW.run_pos := 0;
    NEW.album_done := false;
    IF NEW.track_id IS NULL THEN
        RETURN NEW;
    END IF;
    -- Where the track sits in its album as it is now (present tracks, in
    -- disc and position order), and how many there are.
    SELECT t.album_id,
        (SELECT count(*) FROM tracks o WHERE o.album_id = t.album_id AND o.missing_since IS NULL
           AND (o.album_disc, o.album_position, o.id) <= (t.album_disc, t.album_position, t.id)),
        (SELECT count(*) FROM tracks o WHERE o.album_id = t.album_id AND o.missing_since IS NULL)
      INTO alb, n, total
      FROM tracks t WHERE t.id = NEW.track_id AND t.album_id IS NOT NULL AND t.missing_since IS NULL;
    IF alb IS NULL THEN
        RETURN NEW;
    END IF;
    SELECT l.album_id, l.run_pos INTO prev_album, prev_pos FROM listens l
      WHERE l.user_id = NEW.user_id AND l.started_at < NEW.started_at ORDER BY l.started_at DESC, l.id DESC LIMIT 1;
    IF n = 1 THEN
        NEW.run_pos := 1;
    ELSIF prev_album = alb AND prev_pos = n - 1 THEN
        NEW.run_pos := n;
    END IF;
    NEW.album_done := NEW.run_pos > 0 AND NEW.run_pos = total AND total >= 2;
    RETURN NEW;
END $$;

CREATE FUNCTION listens_stats_after() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.artist_key IS NOT NULL THEN
        INSERT INTO listen_firsts VALUES (NEW.user_id, 'artist', NEW.artist_key, NEW.started_at)
        ON CONFLICT (user_id, kind, key) DO UPDATE SET first_at = least(listen_firsts.first_at, EXCLUDED.first_at);
        INSERT INTO stats_totals VALUES (NEW.user_id, 'artist', NEW.artist_key, NEW.artist, NULL, NULL, 1, NEW.played_ms)
        ON CONFLICT (user_id, kind, key) DO UPDATE SET plays = stats_totals.plays + 1,
            ms = stats_totals.ms + EXCLUDED.ms, label = EXCLUDED.label;
    END IF;
    INSERT INTO listen_firsts VALUES (NEW.user_id, 'song', NEW.song_key, NEW.started_at)
    ON CONFLICT (user_id, kind, key) DO UPDATE SET first_at = least(listen_firsts.first_at, EXCLUDED.first_at);
    IF NEW.title IS NOT NULL THEN
        INSERT INTO stats_totals VALUES (NEW.user_id, 'song', NEW.song_key, NEW.title, NEW.artist, NEW.track_id, 1, NEW.played_ms)
        ON CONFLICT (user_id, kind, key) DO UPDATE SET plays = stats_totals.plays + 1,
            ms = stats_totals.ms + EXCLUDED.ms, label = EXCLUDED.label, sub = EXCLUDED.sub, ref = EXCLUDED.ref;
    END IF;
    IF NEW.album_key IS NOT NULL THEN
        INSERT INTO stats_totals VALUES (NEW.user_id, 'album', NEW.album_key, NEW.album,
            coalesce(NEW.album_artist, NEW.artist), NEW.album_id, 1, NEW.played_ms)
        ON CONFLICT (user_id, kind, key) DO UPDATE SET plays = stats_totals.plays + 1,
            ms = stats_totals.ms + EXCLUDED.ms, label = EXCLUDED.label, sub = EXCLUDED.sub;
    END IF;
    INSERT INTO stats_days VALUES (NEW.user_id, NEW.local_at::date, 1, NEW.played_ms)
    ON CONFLICT (user_id, day) DO UPDATE SET plays = stats_days.plays + 1, ms = stats_days.ms + EXCLUDED.ms;
    INSERT INTO stats_hours VALUES (NEW.user_id, extract(isodow FROM NEW.local_at)::smallint,
        extract(hour FROM NEW.local_at)::smallint, NEW.played_ms)
    ON CONFLICT (user_id, dow, hour) DO UPDATE SET ms = stats_hours.ms + EXCLUDED.ms;
    RETURN NULL;
END $$;

CREATE TRIGGER listens_stats_before BEFORE INSERT ON listens FOR EACH ROW EXECUTE FUNCTION listens_stats_before();
CREATE TRIGGER listens_stats_after AFTER INSERT ON listens FOR EACH ROW EXECUTE FUNCTION listens_stats_after();

-- The local-time parts again, for another time zone.
CREATE FUNCTION stats_use_timezone(tz text) RETURNS boolean LANGUAGE plpgsql AS $$
BEGIN
    IF (SELECT timezone FROM stats_settings) = tz THEN
        RETURN false;
    END IF;
    UPDATE stats_settings SET timezone = tz;
    UPDATE listens SET local_at = started_at AT TIME ZONE tz;
    DELETE FROM stats_days;
    DELETE FROM stats_hours;
    INSERT INTO stats_days SELECT user_id, local_at::date, count(*), sum(played_ms) FROM listens GROUP BY 1, 2;
    INSERT INTO stats_hours SELECT user_id, extract(isodow FROM local_at), extract(hour FROM local_at), sum(played_ms)
        FROM listens GROUP BY 1, 2, 3;
    RETURN true;
END $$;

-- Listens so far (the log exists since v0.3.0).
UPDATE listens SET local_at = started_at AT TIME ZONE 'UTC', artist_key = lower(artist),
    song_key = coalesce(track_id::text, lower(coalesce(title, '')) || '|' || lower(coalesce(artist, ''))),
    album_key = CASE WHEN album_id IS NOT NULL THEN album_id::text
        WHEN album IS NOT NULL THEN 'n:' || lower(album) || '|' || lower(coalesce(album_artist, artist, '')) END;
WITH ord AS (
    SELECT t.id, t.album_id,
        row_number() OVER (PARTITION BY t.album_id ORDER BY t.album_disc, t.album_position, t.id) AS n,
        count(*) OVER (PARTITION BY t.album_id) AS total
    FROM tracks t WHERE t.album_id IS NOT NULL AND t.missing_since IS NULL),
seq AS (
    SELECT l.id, l.user_id, o.album_id, o.n, o.total,
        lag(o.album_id) OVER w AS pa, lag(o.n) OVER w AS pn, l.started_at
    FROM listens l LEFT JOIN ord o ON o.id = l.track_id
    WINDOW w AS (PARTITION BY l.user_id ORDER BY l.started_at, l.id)),
runs AS (
    SELECT *, sum(CASE WHEN album_id IS NOT NULL AND album_id = pa AND n = pn + 1 THEN 0 ELSE 1 END)
        OVER (PARTITION BY user_id ORDER BY started_at, id) AS grp FROM seq),
heads AS (SELECT user_id, grp, min(n) AS first FROM runs GROUP BY 1, 2)
UPDATE listens l SET run_pos = r.n, album_done = r.n = r.total AND r.total >= 2
FROM runs r JOIN heads h USING (user_id, grp)
WHERE l.id = r.id AND r.album_id IS NOT NULL AND h.first = 1;
INSERT INTO listen_firsts SELECT user_id, 'artist', artist_key, min(started_at) FROM listens
    WHERE artist_key IS NOT NULL GROUP BY 1, 3;
INSERT INTO listen_firsts SELECT user_id, 'song', song_key, min(started_at) FROM listens GROUP BY 1, 3;
INSERT INTO stats_totals SELECT user_id, 'artist', artist_key, max(artist), NULL, NULL, count(*), sum(played_ms)
    FROM listens WHERE artist_key IS NOT NULL GROUP BY 1, 3;
INSERT INTO stats_totals SELECT user_id, 'song', song_key, max(title), max(artist), max(track_id), count(*), sum(played_ms)
    FROM listens WHERE title IS NOT NULL GROUP BY 1, 3;
INSERT INTO stats_totals SELECT user_id, 'album', album_key, max(album), max(coalesce(album_artist, artist)), max(album_id),
    count(*), sum(played_ms) FROM listens WHERE album_key IS NOT NULL GROUP BY 1, 3;
INSERT INTO stats_days SELECT user_id, local_at::date, count(*), sum(played_ms) FROM listens GROUP BY 1, 2;
INSERT INTO stats_hours SELECT user_id, extract(isodow FROM local_at), extract(hour FROM local_at), sum(played_ms)
    FROM listens GROUP BY 1, 2, 3;

-- Periods shorter than all time read the log through this alone.
CREATE INDEX listens_stats ON listens (user_id, started_at)
    INCLUDE (local_at, played_ms, artist_key, song_key, album_key, album_done);
-- Albums finished front to back, by period.
CREATE INDEX listens_done ON listens (user_id, started_at) INCLUDE (album_id) WHERE album_done;
