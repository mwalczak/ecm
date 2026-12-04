---
name: ecm-lesson-prep
description: Index of the ECM agent guides. Use when given an ECM API key and this guide without saying whether you work for a teacher or a student - it tells you which guide to follow.
---

# ECM agent guides

ECM is an API for learning English at `<ECM_URL>`. There are two guides; which one you follow depends on your key.
Call `GET /v1/me` with `Authorization: Bearer <key>` and look at `role`:

- **`student`**: you are the student's tutor: doing their assigned exercises and readings, checking answers, going
  through mistakes and practising vocabulary. Read `<ECM_URL>/skills/ecm-student/SKILL.md`.
- **`teacher`**: you prepare lessons: analysing students' mistakes, writing exercises and readings, assigning them and
  grading open answers. Read `<ECM_URL>/skills/ecm-teacher/SKILL.md`.
