-- Words worth learning in a reading, with a short meaning: [{"word": "...", "meaning": "..."}].
ALTER TABLE exercises ADD COLUMN key_words jsonb NOT NULL DEFAULT '[]';

-- Each student's own list of words to remember, trained with spaced repetition: `stage` goes up when the student
-- remembers a word (and the next review moves further away) and back to 0 when they forget it.
CREATE TABLE vocabulary (
    id               uuid PRIMARY KEY,
    student_id       uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    word             text NOT NULL,
    meaning          text,
    example          text,
    exercise_id      uuid REFERENCES exercises (id) ON DELETE SET NULL,
    stage            smallint NOT NULL DEFAULT 0 CHECK (stage BETWEEN 0 AND 5),
    due_on           date NOT NULL DEFAULT current_date,
    reviews          integer NOT NULL DEFAULT 0,
    lapses           integer NOT NULL DEFAULT 0,
    last_reviewed_at timestamptz,
    added_by         uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX vocabulary_student_word ON vocabulary (student_id, lower(word));
CREATE INDEX vocabulary_student_due ON vocabulary (student_id, due_on);
