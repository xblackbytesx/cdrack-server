-- Devices and pairing (decision 61, phase 4 step 1). A phone asks for a
-- code, the person approves it on the web, the phone's poll collects a
-- bearer token. Only SHA-256 of secrets is stored.

CREATE TABLE devices (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    name text NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    token_sha256 bytea NOT NULL UNIQUE,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- Updated at most once a minute per device.
    last_used_at timestamptz
);
CREATE INDEX devices_user ON devices (user_id);

-- A pairing lives until its device collects the token, or it expires
-- (10 minutes). Revoking a device deletes it: nothing to keep.
CREATE TABLE pairings (
    id bigserial PRIMARY KEY,
    -- Shown on the phone, typed on the web (normalized: 8 characters).
    code text NOT NULL UNIQUE CHECK (code ~ '^[A-Z2-9]{8}$'),
    -- The phone's proof that it asked for this code.
    poll_sha256 bytea NOT NULL UNIQUE,
    device_name text NOT NULL CHECK (length(device_name) BETWEEN 1 AND 64),
    state text NOT NULL DEFAULT 'waiting' CHECK (state IN ('waiting', 'approved', 'refused')),
    -- Who approved or refused it; the device becomes theirs.
    user_id bigint REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    CHECK ((state = 'waiting') = (user_id IS NULL))
);
