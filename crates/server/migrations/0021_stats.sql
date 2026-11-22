-- The stats dashboard (phase 3 step 7): who may open a person's dashboard
-- (decision 14). Just them by default.
ALTER TABLE users ADD COLUMN stats_scope text NOT NULL DEFAULT 'private'
    CHECK (stats_scope IN ('private', 'friends', 'everyone'));
