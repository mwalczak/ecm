---
name: ecm-teacher
description: Teacher's assistant for ECM, the English practice API, with a teacher's API key. Use when asked to analyse a student's mistakes and progress, plan what they should practise next, write English exercises or readings, assign them to students or groups, or grade open answers. Covers reading the student's context, choosing what to practise, ECM's exercise format, assigning, and reviewing.
---

# ECM for teachers: prepare, assign and review

ECM is an API for learning English at `<ECM_URL>` (docs: `<ECM_URL>/docs`, OpenAPI: `<ECM_URL>/openapi.json`). A teacher keeps a
tree of categories (Grammar › Conditionals, Vocabulary, Listening…), exercises sit in categories at CEFR levels, and
students answer them. Every answer is kept, so you can see exactly where a student goes wrong and target that.

This guide is for a **teacher's key**: you work for the teacher, preparing and assigning work and helping grade it.
Working with a student's key? Follow the student guide instead: `<ECM_URL>/skills/ecm-student/SKILL.md`.

Send `Authorization: Bearer <key>` on every request. Check with `GET /v1/me` that `role` is `teacher`; if it is
`student`, switch to the student guide. For an agent, create a separate key with `POST /v1/me/keys` (web sign-in keys
expire after 30 days, agent keys don't).

## 1. Read the student

```
GET /v1/students?q=<name>              # find the student's id
GET /v1/students/{id}/context
```

You get, in one call:

- `student`: `level` (CEFR), `native_language` (e.g. `pl`), `goals`, and your `notes`.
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
- For gap-fills, `word_bank` (optional, up to 40) lists words shown above the questions; students drag or tap them
  into the gaps instead of typing. Put in each gap's answer plus one or two extra words, so the last gap isn't a
  giveaway: `"word_bank": ["had taken", "would be", "went"]`. Vocabulary quizzes get one automatically.

## 4. Assign

Exercises are in the library by default: every student can find and do them, and doing one adds it to their work.
Students never see the `rationale`. Send `"shared": false` for an exercise only for the students you assign it to
(e.g. one built from a student's own sentences); `PATCH` with `shared` changes it later.

`assign_to` assigns at once (`assign_to_groups` for whole groups, see `GET /v1/groups`); or later
`POST /v1/exercises/{id}/assignments {"student_ids": […], "group_ids": […]}`, with optional `due_on` and `note`. A
group reaches only its members who aren't paused (on holiday) right now. Leave `due_on` out for practice without a
deadline. Reuse an existing exercise when one fits (`GET /v1/exercises?category=…&level=…`) instead of writing a
near-copy; `GET /v1/exercises?student=<id>` lists what a student already has.

**Vocabulary lists.** `GET /v1/students/{id}/vocabulary` (`?due=true` for today's words) lists a student's words;
`POST /v1/students/{id}/vocabulary {"word": "…", "meaning": "…", "example": "…"}` adds one for them (409 if already
there). The student practises them as flash cards in the web app or with their own agent. For a quick quiz,
`POST /v1/students/{id}/vocabulary/exercises {"count": 10, "due_on": "…"}` makes and assigns an exercise from the
words they have practised least; their answers count as practice of those words.

**Flash cards.** Shared by everyone, by `topic` and `level`; students put their own trainings together from them under
Flashcards. `GET /v1/flashcards/topics` shows what is there. Add up to 1000 at a time with
`POST /v1/flashcards {"cards": [{"topic": "Travel", "level": "B1", "front": "boarding pass", "back": "karta pokładowa", "example": "Have your boarding pass ready."}]}`
(`front` in English; separate equally good translations with `;`). Reuse existing topic names. Sending a card with the
same topic and front updates it, so a corrected list can be sent again. Add cards only when the teacher asks: every
student sees them.

Fix a mistake in an exercise with `PATCH /v1/exercises/{id}` (`items` replaces all items; past attempts keep their
copy).

## 5. Review

`GET /v1/attempts?pending=true` lists attempts with open answers waiting for grading. Grade and comment with
`PATCH /v1/attempts/{id} {"answers": [{"item_id": "q3", "correct": true, "feedback": "…"}], "feedback": "…"}`.
You can also accept an answer the automatic grading marked wrong. Graded answers feed the student's progress and
mistakes. A written (open) answer you mark wrong can be rewritten by the student; the new version comes back to the
review queue with the earlier ones in `earlier_tries`, until you accept it. Say in the feedback what to fix.

## Errors

Errors are `{"error": "bad_request", "message": "…"}`; the message says what to fix (e.g. which item is invalid).
429 means the key's per-minute limit: wait `Retry-After` seconds.
