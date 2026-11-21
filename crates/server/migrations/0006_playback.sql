-- Per-person playback settings for the web player (phase 1 step 8,
-- decisions 10 and 12). ReplayGain is applied only when switched on.
ALTER TABLE users ADD COLUMN quality text NOT NULL DEFAULT 'original'
    CHECK (quality IN ('original', 'opus', 'mp3'));
ALTER TABLE users ADD COLUMN replay_gain text NOT NULL DEFAULT 'off'
    CHECK (replay_gain IN ('off', 'track', 'album', 'auto'));
