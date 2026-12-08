-- Shared exercises form the library every student can browse and do. Exercises students make for themselves and
-- vocabulary quizzes (made from one student's words) stay private.
ALTER TABLE exercises ADD COLUMN shared boolean NOT NULL DEFAULT true;
UPDATE exercises e SET shared = false
 WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = e.author_id AND u.role = 'student')
    OR e.items -> 0 ->> 'id' LIKE 'v-%';
