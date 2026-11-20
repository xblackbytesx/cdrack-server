-- Accounts (decision 16), sessions, and library owners and read grants
-- (decision 6). Phase 1 step 4.

CREATE TABLE users (
    id bigserial PRIMARY KEY,
    -- The login name: lowercase letters, digits, '.', '_' and '-'.
    name text NOT NULL UNIQUE CHECK (name ~ '^[a-z0-9._-]{1,32}$'),
    display_name text NOT NULL CHECK (length(display_name) BETWEEN 1 AND 64),
    -- Argon2id (PHC string).
    passphrase_hash text NOT NULL,
    is_admin boolean NOT NULL DEFAULT false,
    disabled boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now(),
    last_login_at timestamptz
);

-- Browser sessions: the cookie holds 256 random bits, the table only
-- their SHA-256.
CREATE TABLE sessions (
    token_sha256 bytea PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX sessions_user ON sessions (user_id);

-- One owner per library, the only user who edits its metadata (phase 2).
-- Null until the admin assigns one.
ALTER TABLE libraries ADD COLUMN owner_id bigint REFERENCES users ON DELETE SET NULL;

-- Read access for everyone else.
CREATE TABLE library_grants (
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (library_id, user_id)
);
CREATE INDEX library_grants_user ON library_grants (user_id);
