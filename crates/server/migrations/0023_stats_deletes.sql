-- The stats rollups (0022) count listens as they arrive. CDRack itself
-- never deletes a listen (an account's go with the account, rollups
-- included), but any delete (a later "forget my history", a fix by hand)
-- rebuilds the affected people's rollups from what is left. The front to
-- back marks on the remaining listens stay as they were.
CREATE FUNCTION stats_rebuild_user(uid bigint) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM listen_firsts WHERE user_id = uid;
    DELETE FROM stats_totals WHERE user_id = uid;
    DELETE FROM stats_days WHERE user_id = uid;
    DELETE FROM stats_hours WHERE user_id = uid;
    INSERT INTO listen_firsts SELECT user_id, 'artist', artist_key, min(started_at) FROM listens
        WHERE user_id = uid AND artist_key IS NOT NULL GROUP BY 1, 3;
    INSERT INTO listen_firsts SELECT user_id, 'song', song_key, min(started_at) FROM listens
        WHERE user_id = uid GROUP BY 1, 3;
    INSERT INTO stats_totals SELECT user_id, 'artist', artist_key, max(artist), NULL, NULL, count(*), sum(played_ms)
        FROM listens WHERE user_id = uid AND artist_key IS NOT NULL GROUP BY 1, 3;
    INSERT INTO stats_totals SELECT user_id, 'song', song_key, max(title), max(artist), max(track_id), count(*), sum(played_ms)
        FROM listens WHERE user_id = uid AND title IS NOT NULL GROUP BY 1, 3;
    INSERT INTO stats_totals SELECT user_id, 'album', album_key, max(album), max(coalesce(album_artist, artist)),
        max(album_id), count(*), sum(played_ms)
        FROM listens WHERE user_id = uid AND album_key IS NOT NULL GROUP BY 1, 3;
    INSERT INTO stats_days SELECT user_id, local_at::date, count(*), sum(played_ms) FROM listens
        WHERE user_id = uid GROUP BY 1, 2;
    INSERT INTO stats_hours SELECT user_id, extract(isodow FROM local_at), extract(hour FROM local_at), sum(played_ms)
        FROM listens WHERE user_id = uid GROUP BY 1, 2, 3;
END $$;

CREATE FUNCTION listens_stats_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    uid bigint;
BEGIN
    -- Accounts being deleted take their rollups with them (cascade).
    FOR uid IN SELECT DISTINCT g.user_id FROM gone g WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = g.user_id) LOOP
        PERFORM stats_rebuild_user(uid);
    END LOOP;
    RETURN NULL;
END $$;

CREATE TRIGGER listens_stats_deleted AFTER DELETE ON listens
    REFERENCING OLD TABLE AS gone FOR EACH STATEMENT EXECUTE FUNCTION listens_stats_deleted();
