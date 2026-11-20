-- The catalog (phase 1 step 3): libraries and their roots, tracks with
-- their audio identity (decision 5), albums and discs as grouped by core
-- (decision 27), artists, cover art, and the scan log. Owners and read
-- grants (decision 6) arrive with accounts in step 4.

CREATE TABLE libraries (
    id bigserial PRIMARY KEY,
    name text NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Folders the operator declared (absolute paths inside the container).
CREATE TABLE library_roots (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    path text NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE covers (
    id bigserial PRIMARY KEY,
    -- SHA-256 of the source image bytes: one row per distinct image.
    hash text NOT NULL UNIQUE,
    width integer NOT NULL,
    height integer NOT NULL,
    -- '#rrggbb', readable under white text (decision 17).
    accent text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE albums (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    grouping_key text NOT NULL,
    family text NOT NULL,
    title text,
    artist_name text,
    -- 'tagged', 'track' or 'various' (core::album::AlbumArtist).
    artist_kind text NOT NULL CHECK (artist_kind IN ('tagged', 'track', 'various')),
    mb_release text,
    compilation boolean NOT NULL,
    year integer,
    disc_total integer NOT NULL,
    issues jsonb NOT NULL DEFAULT '[]',
    cover_id bigint REFERENCES covers ON DELETE SET NULL,
    -- What the cover was taken from, so unchanged covers are not redone.
    cover_source text,
    -- The earliest track's arrival: "recently added".
    added_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (library_id, grouping_key)
);

CREATE TABLE discs (
    album_id bigint NOT NULL REFERENCES albums ON DELETE CASCADE,
    number integer NOT NULL,
    subtitle text,
    PRIMARY KEY (album_id, number)
);

-- Artists are shared across libraries: one per MusicBrainz id, else one per
-- folded name.
CREATE TABLE artists (
    id bigserial PRIMARY KEY,
    key text NOT NULL UNIQUE,
    name text NOT NULL,
    sort_name text,
    mbid text
);

CREATE TABLE tracks (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    root_id bigint NOT NULL REFERENCES library_roots ON DELETE CASCADE,
    -- Relative to the root, '/'-separated.
    path text NOT NULL,
    size bigint NOT NULL,
    mtime_ns bigint NOT NULL,
    identity text NOT NULL,
    container text NOT NULL,
    missing_since timestamptz,
    -- The raw tag bags as read (decision 23), in priority order.
    tags jsonb NOT NULL,

    -- Effective fields (core::model::Track), for browsing and search.
    title text,
    artist text,
    album text,
    album_artist text,
    track_number integer,
    track_total integer,
    disc_number integer,
    disc_total integer,
    disc_subtitle text,
    date text,
    year integer,
    original_year integer,
    genres text[] NOT NULL DEFAULT '{}',
    compilation boolean NOT NULL DEFAULT false,
    sort_title text,
    sort_artist text,
    sort_album text,
    sort_album_artist text,
    mb_recording text,
    mb_release text,
    mb_release_group text,
    rg_track_gain real,
    rg_track_peak real,
    rg_album_gain real,
    rg_album_peak real,
    -- 'plain' or 'synced' when the file has lyrics.
    lyrics text CHECK (lyrics IN ('plain', 'synced')),
    has_picture boolean NOT NULL DEFAULT false,

    -- Stream facts (core::stream plus lofty's properties).
    codec text,
    sample_rate integer,
    channels smallint,
    bits_per_sample smallint,
    bitrate_kbps integer,
    duration_ms bigint,
    total_samples bigint,
    encoder_delay integer,
    encoder_padding integer,

    -- Where the album grouping put it.
    album_id bigint REFERENCES albums ON DELETE SET NULL,
    album_disc integer,
    album_position integer,

    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- One present track per file; missing tracks keep their old path.
CREATE UNIQUE INDEX tracks_present_path ON tracks (root_id, path) WHERE missing_since IS NULL;
CREATE INDEX tracks_library_identity ON tracks (library_id, identity);
CREATE INDEX tracks_album ON tracks (album_id, album_disc, album_position);

CREATE TABLE track_artists (
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    position integer NOT NULL,
    artist_id bigint NOT NULL REFERENCES artists ON DELETE CASCADE,
    PRIMARY KEY (track_id, position)
);
CREATE INDEX track_artists_artist ON track_artists (artist_id);

CREATE TABLE album_artists (
    album_id bigint NOT NULL REFERENCES albums ON DELETE CASCADE,
    position integer NOT NULL,
    artist_id bigint NOT NULL REFERENCES artists ON DELETE CASCADE,
    PRIMARY KEY (album_id, position)
);
CREATE INDEX album_artists_artist ON album_artists (artist_id);

CREATE TABLE scans (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    state text NOT NULL DEFAULT 'running' CHECK (state IN ('running', 'done', 'failed', 'interrupted')),
    files_seen integer NOT NULL DEFAULT 0,
    identified integer NOT NULL DEFAULT 0,
    new_tracks integer NOT NULL DEFAULT 0,
    retagged integer NOT NULL DEFAULT 0,
    moved integer NOT NULL DEFAULT 0,
    returned integer NOT NULL DEFAULT 0,
    went_missing integer NOT NULL DEFAULT 0,
    unreadable integer NOT NULL DEFAULT 0,
    albums integer NOT NULL DEFAULT 0,
    -- For the operator; never file contents.
    error text
);
CREATE INDEX scans_library ON scans (library_id, started_at DESC);
