-- The greeting on home is optional per person (phase 6 step 0).
ALTER TABLE users ADD COLUMN hide_greeting boolean NOT NULL DEFAULT false;
