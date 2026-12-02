-- Groups of students (a class, a course), so exercises and links can be shared with all of them at once.
CREATE TABLE groups (
    id          uuid PRIMARY KEY,
    name        text NOT NULL,
    description text,
    level       cefr_level,
    created_at  timestamptz NOT NULL DEFAULT now(),
    updated_at  timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX groups_name_key ON groups (lower(name));

CREATE TABLE group_members (
    group_id     uuid NOT NULL REFERENCES groups (id) ON DELETE CASCADE,
    student_id   uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- A paused member (on holiday, on a break) gets nothing shared with the group. With `paused_until`, they are
    -- active again after that day.
    paused       boolean NOT NULL DEFAULT false,
    paused_until date,
    added_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (group_id, student_id)
);
CREATE INDEX group_members_student_id ON group_members (student_id);
