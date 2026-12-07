-- A written answer the teacher marked wrong can be rewritten by the student until the teacher accepts it.
-- teacher_graded: the teacher set `correct` (not the automatic grading). tries: the earlier answers, oldest first,
-- each {"given", "feedback", "at"}.
ALTER TABLE attempt_answers
    ADD COLUMN teacher_graded boolean NOT NULL DEFAULT false,
    ADD COLUMN tries jsonb NOT NULL DEFAULT '[]';

-- Open answers are only ever graded by the teacher.
UPDATE attempt_answers SET teacher_graded = true WHERE type = 'open' AND correct IS NOT NULL;
