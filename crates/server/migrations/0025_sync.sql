-- The phone's catalog mirror (decision 59, phase 4 step 2).
--
-- What a phone sees of an album or a track is one JSON payload, built by
-- the views below. `sync_rows` keeps, per row, the payload as sent, its
-- MD5 and the change number it last changed at (`sync_seq`); a vanished
-- row keeps a tombstone (payload and hash null). Pages read the stored
-- payloads: building them costs about 0.1 ms a row (the perf test), too
-- much to do per request at 200,000 tracks. A refresh (`sync::refresh`) recomputes a
-- library's payloads and gives new numbers only to rows whose payload
-- changed, so a scan that changes nothing changes nothing here.
--
-- Triggers mark a library dirty on any write that can change a payload:
-- tracks, albums, their artists and discs, computed ReplayGain, artist
-- names, the library's ReplayGain source. The mark always takes the
-- `sync_state` row lock, so a refresh that clears it waits for writers
-- in flight, and a write that commits after a refresh began leaves the
-- library dirty again.

CREATE SEQUENCE sync_seq;

CREATE TABLE sync_state (
    library_id bigint PRIMARY KEY REFERENCES libraries ON DELETE CASCADE,
    dirty boolean NOT NULL DEFAULT true
);
INSERT INTO sync_state (library_id) SELECT id FROM libraries;

CREATE TABLE sync_rows (
    kind text NOT NULL CHECK (kind IN ('album', 'track')),
    id bigint NOT NULL,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    -- Null: the row is gone (a tombstone).
    payload jsonb,
    hash text,
    seq bigint NOT NULL,
    PRIMARY KEY (kind, id)
);
CREATE INDEX sync_rows_library_seq ON sync_rows (library_id, seq);

-- Album payloads, without null fields. Times as milliseconds since 1970.
CREATE VIEW sync_albums_v AS
SELECT a.id, a.library_id, jsonb_strip_nulls(jsonb_build_object(
    'id', a.id,
    'library', a.library_id,
    'title', a.title,
    'artist', a.artist_name,
    'artists', (SELECT coalesce(jsonb_agg(jsonb_build_object('id', ar.id, 'name', ar.name, 'sort', ar.sort_name)
                  ORDER BY aa.position), '[]'::jsonb)
                FROM album_artists aa JOIN artists ar ON ar.id = aa.artist_id WHERE aa.album_id = a.id),
    'compilation', a.compilation,
    'year', a.year,
    'disc_total', a.disc_total,
    'discs', (SELECT coalesce(jsonb_agg(jsonb_build_object('number', d.number, 'subtitle', d.subtitle)
                ORDER BY d.number), '[]'::jsonb) FROM discs d WHERE d.album_id = a.id),
    'cover', c.hash,
    'accent', c.accent,
    'added_ms', (extract(epoch FROM a.added_at) * 1000)::bigint,
    'sort_title', a.sort_title,
    'sort_artist', a.sort_artist,
    'track_count', a.track_count,
    'duration_ms', a.duration_ms,
    'formats', to_jsonb(a.formats),
    'genres', to_jsonb(a.genres),
    'mb_release', a.mb_release
)) AS payload
FROM albums a LEFT JOIN covers c ON c.id = a.cover_id;

-- Track payloads. ReplayGain as the player gets it (web/api.rs `ITEM`):
-- the file's values, or the computed ones where the file has none or
-- the library prefers them; gain and peak from one source.
CREATE VIEW sync_tracks_v AS
SELECT t.id, t.library_id, jsonb_strip_nulls(jsonb_build_object(
    'id', t.id,
    'library', t.library_id,
    'album_id', t.album_id,
    'album_disc', t.album_disc,
    'album_position', t.album_position,
    'title', t.title,
    'artist', t.artist,
    'artists', (SELECT coalesce(jsonb_agg(jsonb_build_object('id', ar.id, 'name', ar.name, 'sort', ar.sort_name)
                  ORDER BY ta.position), '[]'::jsonb)
                FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id WHERE ta.track_id = t.id),
    'album', t.album,
    'album_artist', t.album_artist,
    'track_number', t.track_number,
    'track_total', t.track_total,
    'disc_number', t.disc_number,
    'disc_total', t.disc_total,
    'disc_subtitle', t.disc_subtitle,
    'date', t.date,
    'year', t.year,
    'original_year', t.original_year,
    'genres', to_jsonb(t.genres),
    'compilation', t.compilation,
    'sort_title', t.sort_title,
    'sort_artist', t.sort_artist,
    'sort_album', t.sort_album,
    'mb_recording', t.mb_recording,
    'codec', t.codec,
    'container', t.container,
    'sample_rate', t.sample_rate,
    'channels', t.channels,
    'bits_per_sample', t.bits_per_sample,
    'bitrate_kbps', t.bitrate_kbps,
    'duration_ms', t.duration_ms,
    'samples', t.total_samples,
    'size', t.size,
    'audio_id', t.identity,
    'missing', t.missing_since IS NOT NULL,
    'rg_track_gain', CASE WHEN rt.use THEN rg.track_gain ELSE t.rg_track_gain END,
    'rg_track_peak', CASE WHEN rt.use THEN rg.track_peak ELSE t.rg_track_peak END,
    'rg_album_gain', CASE WHEN ra.use THEN rg.album_gain ELSE t.rg_album_gain END,
    'rg_album_peak', CASE WHEN ra.use THEN rg.album_peak ELSE t.rg_album_peak END
)) AS payload
FROM tracks t JOIN libraries l ON l.id = t.library_id
LEFT JOIN replay_gain rg ON rg.track_id = t.id AND rg.identity = t.identity AND rg.error IS NULL
CROSS JOIN LATERAL (SELECT rg.track_gain IS NOT NULL
    AND (t.rg_track_gain IS NULL OR l.replay_gain_source = 'computed') AS use) rt
CROSS JOIN LATERAL (SELECT rg.album_gain IS NOT NULL AND rg.album_id = t.album_id
    AND (t.rg_album_gain IS NULL OR l.replay_gain_source = 'computed') AS use) ra;

-- Marking. Statement triggers with transition tables: one mark per
-- statement and library, whatever the row count.
CREATE FUNCTION sync_mark(libs bigint[]) RETURNS void LANGUAGE sql AS $$
    UPDATE sync_state SET dirty = true WHERE library_id = ANY(libs)
$$;

CREATE FUNCTION sync_mark_direct() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'DELETE' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT library_id FROM new_rows));
    END IF;
    IF TG_OP <> 'INSERT' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT library_id FROM old_rows));
    END IF;
    RETURN NULL;
END $$;

CREATE FUNCTION sync_mark_by_track() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'DELETE' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT t.library_id FROM new_rows n JOIN tracks t ON t.id = n.track_id));
    END IF;
    IF TG_OP <> 'INSERT' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT t.library_id FROM old_rows o JOIN tracks t ON t.id = o.track_id));
    END IF;
    RETURN NULL;
END $$;

CREATE FUNCTION sync_mark_by_album() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'DELETE' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT a.library_id FROM new_rows n JOIN albums a ON a.id = n.album_id));
    END IF;
    IF TG_OP <> 'INSERT' THEN
        PERFORM sync_mark(ARRAY(SELECT DISTINCT a.library_id FROM old_rows o JOIN albums a ON a.id = o.album_id));
    END IF;
    RETURN NULL;
END $$;

-- An artist's name or sort name: every library that has the artist.
CREATE FUNCTION sync_mark_by_artist() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM sync_mark(ARRAY(SELECT DISTINCT la.library_id FROM new_rows n
        JOIN library_artists la ON la.artist_id = n.id));
    PERFORM sync_mark(ARRAY(SELECT DISTINCT t.library_id FROM new_rows n
        JOIN track_artists ta ON ta.artist_id = n.id JOIN tracks t ON t.id = ta.track_id));
    RETURN NULL;
END $$;

CREATE FUNCTION sync_mark_library() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        INSERT INTO sync_state (library_id) SELECT id FROM new_rows ON CONFLICT DO NOTHING;
    ELSE
        PERFORM sync_mark(ARRAY(SELECT n.id FROM new_rows n JOIN old_rows o ON o.id = n.id
            WHERE n.replay_gain_source IS DISTINCT FROM o.replay_gain_source OR n.name IS DISTINCT FROM o.name));
    END IF;
    RETURN NULL;
END $$;

CREATE TRIGGER sync_tracks_i AFTER INSERT ON tracks REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();
CREATE TRIGGER sync_tracks_u AFTER UPDATE ON tracks REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();
CREATE TRIGGER sync_tracks_d AFTER DELETE ON tracks REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();

CREATE TRIGGER sync_albums_i AFTER INSERT ON albums REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();
CREATE TRIGGER sync_albums_u AFTER UPDATE ON albums REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();
CREATE TRIGGER sync_albums_d AFTER DELETE ON albums REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_direct();

CREATE TRIGGER sync_track_artists_i AFTER INSERT ON track_artists REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_track();
CREATE TRIGGER sync_track_artists_d AFTER DELETE ON track_artists REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_track();
CREATE TRIGGER sync_replay_gain_i AFTER INSERT ON replay_gain REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_track();
CREATE TRIGGER sync_replay_gain_u AFTER UPDATE ON replay_gain REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_track();
CREATE TRIGGER sync_replay_gain_d AFTER DELETE ON replay_gain REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_track();

CREATE TRIGGER sync_album_artists_i AFTER INSERT ON album_artists REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_album();
CREATE TRIGGER sync_album_artists_d AFTER DELETE ON album_artists REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_album();
CREATE TRIGGER sync_discs_i AFTER INSERT ON discs REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_album();
CREATE TRIGGER sync_discs_u AFTER UPDATE ON discs REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_album();
CREATE TRIGGER sync_discs_d AFTER DELETE ON discs REFERENCING OLD TABLE AS old_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_album();

CREATE TRIGGER sync_artists_u AFTER UPDATE ON artists REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_by_artist();

CREATE TRIGGER sync_libraries_i AFTER INSERT ON libraries REFERENCING NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_library();
CREATE TRIGGER sync_libraries_u AFTER UPDATE ON libraries REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows
    FOR EACH STATEMENT EXECUTE FUNCTION sync_mark_library();
