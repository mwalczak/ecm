---
name: ecm-lesson-prep
description: Prepare an English student's next lesson with ECM. Use when asked to make, assign or review English exercises for a student, to analyse a student's mistakes and progress, or to plan what a student should practise next, with an ECM API key (a teacher's or a student's). Covers reading the student's context, choosing what to practise, writing exercises in ECM's item format, assigning them, and grading open answers.
---

# Preparing the next lesson with ECM

ECM is an API for learning English at `<ECM_URL>` (docs: `<ECM_URL>/docs`, OpenAPI: `<ECM_URL>/openapi.json`). A teacher keeps a
tree of categories (Grammar › Conditionals, Vocabulary, Listening…), exercises sit in categories at CEFR levels, and
students answer them. Every answer is kept, so you can see exactly where a student goes wrong and target that.

Send `Authorization: Bearer <key>` on every request. Who you act for depends on the key:

| Key | You can |
|---|---|
| Teacher's | Read any student's context, create exercises, assign them to any student, review open answers. |
| Student's | Read that student's own context (`me`), create exercises for them (assigned to them automatically), and submit **their** answers. |

Start with `GET /v1/me`: `role` tells you which one you have.

People get a key by e-mail when the teacher adds them, or by signing in with Google in the web app; for an agent,
create a separate key with `POST /v1/me/keys` (web sign-in keys expire after 30 days, agent keys don't).

## 1. Read the student

```
GET /v1/students/{id}/context          # teacher; {id} from GET /v1/students?q=<name>
GET /v1/students/me/context            # student
```

You get, in one call:

- `student`: `level` (CEFR), `native_language` (e.g. `pl`), `goals`, and for teachers `notes`.
- `progress.categories`: accuracy per category, weakest first. `progress.skills`: per item skill, most mistakes
  first, with `last_wrong_at`.
- `recent_mistakes`: the question, what the student `given`, what was `expected`, the `explanation`, the teacher's
  `feedback`.
- `open_assignments`: what the student already has to do. Don't duplicate it.
- `recent_attempts`: what they did lately and how it went.
- `vocabulary`: words the student is learning (added from readings, by themselves or by the teacher), least known
  first. `stage` 0 is new or just forgotten, 5 well known; `lapses` counts how often they forgot it.

More history: `GET /v1/students/{id}/mistakes?skill=…&category=…&since=…` (paged with `limit`/`offset`).

Then `GET /v1/categories?format=flat`: every category with its `slug`, `path` and `levels` (what the teacher wants
covered at each level). Put exercises only in existing categories; ask the teacher before inventing a new one.

## 2. Choose what to practise

- Prefer skills with several recent mistakes, then skills not practised for a while, then the next thing the
  category's `levels` describe for the student's level.
- Read the actual wrong answers. A pattern (always "would" in the if-clause, "make" for "do") tells you what the
  distractors and the explanation must address.
- Stay at the student's level; go one level up only for skills they get right consistently.
- Fit their `goals` (topics, vocabulary, exam format).
- Work words from `vocabulary` into exercises, especially low `stage` and high `lapses` ones: gap-fills in new
  sentences, choosing the right word, using it in an open answer. Use the skill `vocabulary`.
- When `native_language` is set, think about interference from that language and write `l1_note`s.

Say in `rationale` why you made the exercise, e.g. "4 of 6 mixed-conditional items wrong in the last two weeks,
always 'would' in the if-clause". The teacher reads it.

## 3. Write the exercise

`POST /v1/exercises`:

```json
{
  "category": "conditionals",
  "level": "C1",
  "title": "Mixed conditionals: past cause, present result",
  "description": "Choose or write the right form.",
  "l1": "pl",
  "rationale": "Missed 4 of 6 mixed-conditional items last week; puts 'would' in the if-clause.",
  "items": [
    {
      "type": "multiple_choice",
      "skill": "mixed-conditional",
      "prompt": "If I ___ the job in Berlin, I would be living in Germany now.",
      "options": [{"id": "a", "text": "took"}, {"id": "b", "text": "had taken"}, {"id": "c", "text": "would take"}],
      "correct_option_id": "b",
      "hint": "The 'if' part is about the past.",
      "explanation": "Past condition → had + past participle; present result → would + infinitive.",
      "l1_note": "Polish uses 'gdybym wziął' for both; English marks the past with 'had taken'."
    },
    {
      "type": "gap_fill",
      "skill": "mixed-conditional",
      "prompt": "If she ___ (not miss) the train, she would be here by now.",
      "answers": ["hadn't missed", "had not missed"],
      "explanation": "Past condition, present result."
    },
    {
      "type": "open",
      "skill": "mixed-conditional",
      "prompt": "Write one sentence about a past decision that still affects your life.",
      "answers": ["If I hadn't studied IT, I wouldn't be working at a bank now."]
    }
  ],
  "assign_to": ["<student id>"],
  "due_on": "2026-12-10",
  "note": "Before Thursday's lesson"
}
```

Item rules:

- `multiple_choice`: 2–10 `options` (`id`s default to `a`, `b`, `c`…) and `correct_option_id`. Build distractors
  from the student's real wrong answers.
- `gap_fill`: `answers` lists every accepted answer. Case, spacing, typographic quotes and final punctuation are
  ignored; anything else must be listed (contractions, both spellings).
- `open`: the teacher grades it; `answers` are samples. Use one or two per exercise for production practice.
- `skill`: a short kebab-case name. **Reuse the names in `progress.skills`** so mistakes keep adding up to the same
  skill; make a new one only for something new.
- `hint` is shown before answering; `explanation` and `l1_note` only after. Every item should have an explanation.
- 8–12 items is a good exercise. Put a reading text or transcript in `passage`, audio or video in `media_url`.
- For a reading, list in `key_words` the 5–12 words in the passage most worth learning at its level, each with a short
  `meaning` in simple English: `[{"word": "reluctant", "meaning": "not wanting to do something"}]`. Write each word
  as it appears in the passage (`thrived`, `look forward to`), so the app can highlight it; students tap them to add
  them to their vocabulary list.

Teachers: `assign_to` assigns at once (`assign_to_groups` for whole groups, see `GET /v1/groups`); or later
`POST /v1/exercises/{id}/assignments {"student_ids": […], "group_ids": […]}`. A group reaches only its members
who aren't paused (on holiday) right now.
Students: the exercise is assigned to them automatically.

**Vocabulary lists.** `GET /v1/students/{id}/vocabulary` (`?due=true` for today's words) lists a student's words;
`POST /v1/students/{id}/vocabulary {"word": "…", "meaning": "…", "example": "…"}` adds one (409 if already there).
The student practises them as flash cards in the web app (`POST /v1/vocabulary/{id}/reviews {"remembered": true}`).

**Acting for a student:** you see the answers because you wrote the exercise. Don't show them, the explanations or
the L1 notes before the student has answered. Submit only the student's own answers (see section 4).

## 4. Practising with a student (student's key)

With a student's own key you are their tutor between lessons. The teacher sees everything you do: the exercises you
make (with your `rationale`) and every answer the student gives.

1. **Diagnose.** Read `GET /v1/students/me/context`. Tell the student in two or three sentences, in plain words,
   what they do well and where they keep going wrong, quoting one or two of their real mistakes.
2. **Do the teacher's work first.** If `open_assignments` has something due, offer that before anything new. Fetch it
   with `GET /v1/exercises/{id}` (students get it without answers).
3. **Make extra practice** for the weakest skill, as in section 3: at their level, 8–12 items, reusing skill names,
   with explanations and notes for their `native_language`. It is assigned to them automatically. Make at most one or
   two a day; the teacher assigns the main work.
4. **Ask, don't tell.** Give the questions one at a time, with the options for multiple choice. Give a `hint` only
   when asked. Never reveal answers, explanations or L1 notes before they have answered everything.
5. **Submit exactly what they answered**, never a corrected version:
   `POST /v1/exercises/{id}/attempts {"answers": [{"item_id": "q1", "answer": "b"}, …]}` (the option id, or the
   typed text). Unanswered items count as wrong. Open answers wait for the teacher.
6. **Go through the result.** The attempt shows what was right, the right answers, explanations and L1 notes. Explain
   each mistake briefly, then offer to try again later; a new attempt is kept alongside the old one.

You can't see other students, change the student's level or the teacher's notes, or assign work to anyone else. The
student can change their own `goals` and `native_language` with `PATCH /v1/students/me`; ask before you do.

## 5. Review (teacher's key)

`GET /v1/attempts?pending=true` lists attempts with open answers waiting for grading. Grade and comment with
`PATCH /v1/attempts/{id} {"answers": [{"item_id": "q3", "correct": true, "feedback": "…"}], "feedback": "…"}`.
You can also accept an answer the automatic grading marked wrong. Graded answers feed the student's progress and
mistakes.

## Errors

Errors are `{"error": "bad_request", "message": "…"}`; the message says what to fix (e.g. which item is invalid).
429 means the key's per-minute limit: wait `Retry-After` seconds. Students get 404 for anything that isn't theirs.
