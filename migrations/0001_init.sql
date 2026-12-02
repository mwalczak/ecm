CREATE TYPE user_role AS ENUM ('teacher', 'student');
-- CEFR levels, in order.
CREATE TYPE cefr_level AS ENUM ('A1', 'A2', 'B1', 'B2', 'C1', 'C2');
CREATE TYPE item_type AS ENUM ('multiple_choice', 'gap_fill', 'open');
CREATE TYPE assignment_status AS ENUM ('assigned', 'submitted', 'completed');

CREATE TABLE users (
    id              uuid PRIMARY KEY,
    email           text NOT NULL,
    name            text,
    role            user_role NOT NULL,
    -- The student's profile; null for teachers. `level` is the CEFR level the teacher assessed.
    level           cefr_level,
    -- ISO 639-1 code of the student's first language, e.g. `pl`, so exercises can carry notes for it.
    native_language text,
    goals           text,
    -- The teacher's notes about a student; never shown to the student.
    notes           text,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX users_email_key ON users (lower(email));

-- Only the SHA-256 of a key is stored; `prefix` identifies it in listings.
CREATE TABLE api_keys (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name         text,
    prefix       text NOT NULL,
    hash         bytea NOT NULL UNIQUE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_used_at timestamptz,
    revoked_at   timestamptz
);
CREATE INDEX api_keys_user_id ON api_keys (user_id);

-- The teacher's tree of what there is to learn: Grammar › Conditionals › Third conditional, Vocabulary, Listening…
CREATE TABLE categories (
    id          uuid PRIMARY KEY,
    parent_id   uuid REFERENCES categories (id),
    -- Short, stable name for agents and imports, e.g. `conditionals`.
    slug        text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$'),
    name        text NOT NULL,
    description text,
    -- What the category covers at each level: {"B1": "…", "C1": "…"}.
    levels      jsonb NOT NULL DEFAULT '{}',
    position    integer NOT NULL DEFAULT 0,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX categories_parent_id ON categories (parent_id);

CREATE TABLE exercises (
    id          uuid PRIMARY KEY,
    category_id uuid NOT NULL REFERENCES categories (id),
    -- Optional stable name, e.g. `cleft-c1`; imports update the exercise with the same slug.
    slug        text UNIQUE CHECK (slug ~ '^[a-z0-9]+(-[a-z0-9]+)*$'),
    -- The level, or the range `level`–`level_max` (e.g. C1–C2).
    level       cefr_level NOT NULL,
    level_max   cefr_level CHECK (level_max >= level),
    title       text NOT NULL,
    description text,
    -- A reading text or listening transcript the items refer to, and a link to audio or video.
    passage     text,
    media_url   text,
    -- The language `l1_note`s are written for, e.g. `pl`.
    l1          text,
    items       jsonb NOT NULL,
    -- Why the exercise was made, e.g. by an agent: "missed 4 of 6 third-conditional items last week".
    rationale   text,
    author_id   uuid REFERENCES users (id) ON DELETE SET NULL,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX exercises_category_id ON exercises (category_id);
CREATE INDEX exercises_author_id ON exercises (author_id);

CREATE TABLE assignments (
    id          uuid PRIMARY KEY,
    exercise_id uuid NOT NULL REFERENCES exercises (id),
    student_id  uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    assigned_by uuid REFERENCES users (id) ON DELETE SET NULL,
    note        text,
    due_on      date,
    -- assigned: not tried yet; submitted: the latest attempt waits for the teacher; completed: fully graded.
    status      assignment_status NOT NULL DEFAULT 'assigned',
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (exercise_id, student_id)
);
CREATE INDEX assignments_student_id ON assignments (student_id, created_at DESC);

CREATE TABLE attempts (
    id            uuid PRIMARY KEY,
    assignment_id uuid NOT NULL REFERENCES assignments (id) ON DELETE CASCADE,
    student_id    uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    exercise_id   uuid NOT NULL REFERENCES exercises (id),
    -- The teacher's comment on the whole attempt.
    feedback      text,
    created_at    timestamptz NOT NULL DEFAULT now(),
    -- When the last ungraded (open) answer was graded.
    reviewed_at   timestamptz
);
CREATE INDEX attempts_assignment_id ON attempts (assignment_id, created_at);
CREATE INDEX attempts_student_id ON attempts (student_id, created_at DESC);

-- Each answer keeps a copy of its item, so the history stays true when the exercise is edited later.
CREATE TABLE attempt_answers (
    attempt_id  uuid NOT NULL REFERENCES attempts (id) ON DELETE CASCADE,
    item_id     text NOT NULL,
    position    integer NOT NULL,
    type        item_type NOT NULL,
    skill       text,
    prompt      text NOT NULL,
    given       text NOT NULL,
    expected    jsonb NOT NULL,
    explanation text,
    l1_note     text,
    -- Null until the teacher grades it (open items).
    correct     boolean,
    feedback    text,
    PRIMARY KEY (attempt_id, item_id)
);
CREATE INDEX attempt_answers_skill ON attempt_answers (lower(skill));

-- The action log: who did what, when, and what changed ({"field": {"from": …, "to": …}}).
-- No foreign keys, so the history outlives what it describes.
CREATE TABLE events (
    id            uuid PRIMARY KEY,
    at            timestamptz NOT NULL DEFAULT now(),
    actor_user_id uuid,
    action        text NOT NULL,
    entity        text NOT NULL,
    entity_id     uuid NOT NULL,
    -- The student the event concerns, if any.
    student_id    uuid,
    changes       jsonb NOT NULL DEFAULT '{}'
);
CREATE INDEX events_at ON events (at DESC);
CREATE INDEX events_actor_user ON events (actor_user_id, at DESC);
CREATE INDEX events_student ON events (student_id, at DESC);
CREATE INDEX events_entity ON events (entity, entity_id, at);
