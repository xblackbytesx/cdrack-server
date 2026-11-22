-- Friends (decision 14, phase 3 step 4): mutual links between accounts of
-- this server. One row per pair, whoever asked first; pending until the
-- other accepts. Declining or removing deletes the row.
CREATE TABLE friendships (
    id bigserial PRIMARY KEY,
    requester bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    addressee bigint NOT NULL REFERENCES users ON DELETE CASCADE,
    state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'accepted')),
    created_at timestamptz NOT NULL DEFAULT now(),
    accepted_at timestamptz,
    CHECK (requester <> addressee)
);
CREATE UNIQUE INDEX friendships_pair ON friendships (least(requester, addressee), greatest(requester, addressee));
CREATE INDEX friendships_addressee ON friendships (addressee, state);
