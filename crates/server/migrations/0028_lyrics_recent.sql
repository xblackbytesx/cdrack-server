-- The admin's Lyrics page (decision 86) lists LRCLIB's latest answers.
CREATE INDEX lyrics_lrclib_recent ON lyrics (updated_at DESC) WHERE source = 'lrclib';
