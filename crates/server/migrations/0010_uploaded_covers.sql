-- Covers the owner uploads (phase 2 step 3). They are not derived data,
-- so the bytes live here, never in the cache or a library folder; the
-- thumbnails derived from them go to the cache like any cover's. The
-- overlay's `cover` field names one by its hash.
CREATE TABLE uploaded_covers (
    hash text PRIMARY KEY CHECK (hash ~ '^[0-9a-f]{64}$'),
    bytes bytea NOT NULL,
    width integer NOT NULL,
    height integer NOT NULL,
    uploaded_by bigint REFERENCES users ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
