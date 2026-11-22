-- Scrobbling to Last.fm (phase 3 step 6, decision 48). One connection per
-- account: the session key Last.fm gave after its own sign-in. Deleted on
-- disconnect.
CREATE TABLE lastfm_accounts (
    user_id bigint PRIMARY KEY REFERENCES users ON DELETE CASCADE,
    name text NOT NULL,
    session_key text NOT NULL,
    connected_at timestamptz NOT NULL DEFAULT now(),
    -- Last.fm refused the session key: nothing is sent until the person
    -- connects again (their listens wait).
    broken boolean NOT NULL DEFAULT false,
    -- Back-off after a failed request: consecutive failures, and when to
    -- try again.
    failures integer NOT NULL DEFAULT 0,
    retry_after timestamptz,
    last_error text,
    last_sent_at timestamptz
);

-- The sign-in round trip: made when the person clicks Connect, used once
-- by the callback, by the same account, within ten minutes.
CREATE TABLE lastfm_states (
    state text PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- What Last.fm is told, as the catalog showed it when played.
ALTER TABLE listens ADD COLUMN track_number integer;
-- Why Last.fm ignored a scrobble ('failed').
ALTER TABLE listens ADD COLUMN scrobble_note text;

CREATE INDEX listens_scrobble_pending ON listens (user_id, started_at) WHERE scrobble = 'pending';
