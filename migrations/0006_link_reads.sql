-- Students mark links they have read; teachers see who has.
CREATE TABLE link_reads (
    link_id    uuid NOT NULL REFERENCES links (id) ON DELETE CASCADE,
    student_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    read_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (link_id, student_id)
);
CREATE INDEX link_reads_student_id ON link_reads (student_id);
