-- Flash cards shared by everyone, by topic and level. Teachers fill them in; adding a card again (same topic and
-- front, ignoring case) updates it.
CREATE TABLE flashcards (
    id         uuid PRIMARY KEY,
    topic      text NOT NULL,
    level      cefr_level,
    front      text NOT NULL,
    back       text NOT NULL,
    example    text,
    created_by uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX flashcards_topic_front ON flashcards (lower(topic), lower(front));

-- How well each person knows a card they have practised, with the same stages as `vocabulary`.
CREATE TABLE flashcard_progress (
    user_id          uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    card_id          uuid NOT NULL REFERENCES flashcards (id) ON DELETE CASCADE,
    stage            smallint NOT NULL CHECK (stage BETWEEN 0 AND 5),
    due_on           date NOT NULL,
    reviews          integer NOT NULL DEFAULT 1,
    lapses           integer NOT NULL DEFAULT 0,
    last_reviewed_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, card_id)
);
CREATE INDEX flashcard_progress_card_id ON flashcard_progress (card_id);

-- The trainings people put together and saved, to start again with one tap.
CREATE TABLE flashcard_trainings (
    id         uuid PRIMARY KEY,
    user_id    uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name       text NOT NULL,
    settings   jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX flashcard_trainings_user_name ON flashcard_trainings (user_id, lower(name));
