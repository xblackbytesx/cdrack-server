-- The owner's edits (decision 7, keyed by track id: phase 2 plan). One row
-- per edited field; no row = the file's value. A null value clears the
-- field (hides the file's value). Values are core::overlay::Value as JSON.
CREATE TABLE overlays (
    track_id bigint NOT NULL REFERENCES tracks ON DELETE CASCADE,
    field text NOT NULL,
    value jsonb,
    -- The changeset that set it (phase 2 step 2 adds the reference).
    changeset_id bigint,
    set_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (track_id, field)
);
