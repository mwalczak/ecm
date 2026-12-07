-- Words students drag (or tap) into the gaps instead of typing them, e.g. in vocabulary exercises.
ALTER TABLE exercises ADD COLUMN word_bank jsonb NOT NULL DEFAULT '[]';
