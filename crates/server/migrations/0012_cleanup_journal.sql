-- The leftover tag cleanup (phase 2 step 5) also removes bytes after the
-- audio (an MP3's APE and ID3v1 tags). The journal keeps them so an undo
-- puts the file back exactly: the original tail, and how long the tail
-- the write left is.
ALTER TABLE write_journal
    ADD COLUMN kind text NOT NULL DEFAULT 'tags' CHECK (kind IN ('tags', 'cleanup')),
    ADD COLUMN tail_before bytea NOT NULL DEFAULT '\x'::bytea,
    ADD COLUMN tail_after_len integer NOT NULL DEFAULT 0;
