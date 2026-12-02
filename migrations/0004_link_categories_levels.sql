-- Links get a category from the tree, CEFR levels and an audience, instead of a free-text section.
ALTER TABLE links ADD COLUMN category_id uuid REFERENCES categories (id) ON DELETE SET NULL;
ALTER TABLE links ADD COLUMN level cefr_level;
ALTER TABLE links ADD COLUMN level_max cefr_level CHECK (level_max >= level);

-- Who sees a link besides teachers: nobody, every student, or the students in link_students.
CREATE TYPE link_audience AS ENUM ('teachers', 'all_students', 'selected_students');
ALTER TABLE links ADD COLUMN audience link_audience NOT NULL DEFAULT 'teachers';
CREATE TABLE link_students (
    link_id    uuid NOT NULL REFERENCES links (id) ON DELETE CASCADE,
    student_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (link_id, student_id)
);
CREATE INDEX link_students_student_id ON link_students (student_id);

-- A section named like a category (e.g. "Reading") moves into that category; top-level categories first.
UPDATE links l SET category_id = (
    SELECT c.id FROM categories c WHERE lower(c.name) = lower(l.section) ORDER BY c.parent_id NULLS FIRST, c.id LIMIT 1
);
ALTER TABLE links DROP COLUMN section;
CREATE INDEX links_category_id ON links (category_id);
