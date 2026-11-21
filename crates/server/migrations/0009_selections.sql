-- The owner's selection for the editor (phase 2 step 3): tracks collected
-- across pages, one set per account. Only tracks in libraries the account
-- owns are ever inserted.
CREATE TABLE selections (
    user_id bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    added_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, track_id)
);
