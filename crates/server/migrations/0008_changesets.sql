-- The owner's edits go through changesets (decision 7, phase 2 step 2): a
-- draft collects changes, Apply writes them to the overlay in one
-- transaction, and a revert is a new changeset, so history only grows.
CREATE TABLE changesets (
    id bigserial PRIMARY KEY,
    library_id bigint NOT NULL REFERENCES libraries ON DELETE CASCADE,
    author_id bigint REFERENCES users ON DELETE SET NULL,
    state text NOT NULL DEFAULT 'draft' CHECK (state IN ('draft', 'applied', 'reverted')),
    -- Set on a changeset that undoes another.
    reverts bigint REFERENCES changesets ON DELETE SET NULL,
    note text CHECK (length(note) <= 500),
    created_at timestamptz NOT NULL DEFAULT now(),
    applied_at timestamptz,
    CHECK ((state = 'draft') = (applied_at IS NULL))
);
CREATE INDEX changesets_library ON changesets (library_id, id DESC);

-- One field of one track. `edit` is what happens to the overlay field:
-- set to `value`, clear (hide the file's value), or unset (back to the
-- file's value). `before` is the effective value when the change was
-- staged (null = none); Apply refuses when it no longer holds. `prior_*`
-- is the overlay field as it was when the change applied, for reverts.
CREATE TABLE changes (
    changeset_id bigint NOT NULL REFERENCES changesets ON DELETE CASCADE,
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    field text NOT NULL,
    edit text NOT NULL CHECK (edit IN ('set', 'clear', 'unset')),
    value jsonb,
    before jsonb,
    prior_edit text CHECK (prior_edit IN ('set', 'clear', 'unset')),
    prior_value jsonb,
    PRIMARY KEY (changeset_id, track_id, field),
    CHECK ((edit = 'set') = (value IS NOT NULL)),
    CHECK ((prior_edit = 'set') = (prior_value IS NOT NULL))
);
CREATE INDEX changes_track ON changes (track_id);

ALTER TABLE overlays
    ADD CONSTRAINT overlays_changeset FOREIGN KEY (changeset_id) REFERENCES changesets ON DELETE SET NULL;
