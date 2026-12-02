# ECM

An API for learning English, built for **AI agents**: a teacher keeps a tree of what there is to learn, exercises are
assigned to students, every answer is kept, and agents (the teacher's or the students' own) read each student's
history and mistakes to prepare better exercises for the next lesson. There is no frontend yet. Clients and agents
read the OpenAPI document.

Rust · Axum · SQLx · Postgres 17 · a small distroless image. Same foundations as [PMO](https://github.com/mwalczak/pmo).

- **API docs:** `https://<API_HOST>/` (→ `/docs`) · **OpenAPI:** `https://<API_HOST>/openapi.json`
- **For agents preparing lessons:** the [`ecm-lesson-prep` skill](.claude/skills/ecm-lesson-prep/SKILL.md), also
  served at `https://<API_HOST>/skills/ecm-lesson-prep/SKILL.md`

## Concepts

| | |
|---|---|
| **Users** | `teacher` (manages students, categories, exercises; assigns and reviews) or `student`. For now there is one teacher, set with `TEACHER_EMAILS`, who adds students. Sign-in with Google comes later. |
| **Keys** | `Authorization: Bearer ecm_u_…`. Only their SHA-256 is stored. Everyone can create more keys (one per AI agent) and revoke their own. Each key is rate limited (`RATE_LIMIT_PER_MINUTE`). |
| **Students** | `level` (CEFR A1–C2, set by the teacher), `native_language` (e.g. `pl`), `goals`, and the teacher's `notes` (never shown to the student). Students see and edit only themselves (`/v1/students/me`); they can't change their level. |
| **Categories** | The teacher's tree: Grammar › Conditionals, Vocabulary › Work, Listening… Each has a `slug` (used by agents and imports), a position among its siblings, and `levels`: what it covers at each CEFR level, e.g. `{"B1": "First and second conditional", "C1": "Mixed conditionals, inversion"}`. |
| **Exercises** | A set of items in a category, at a `level` or a range (`level`–`level_max`, e.g. C1–C2), with an optional `passage` (reading text, transcript), `media_url`, and `rationale` (why it was made). Items are `multiple_choice` (options + `correct_option_id`), `gap_fill` (accepted `answers`) or `open` (graded by the teacher), each with a `skill`, `hint`, `explanation` and an `l1_note` for speakers of the exercise's `l1`. |
| **Visibility** | Teachers see every exercise. Students see the ones assigned to them and the ones they made, **without answers, explanations or L1 notes until they submit an attempt**. Hints are shown before answering. |
| **Student-made exercises** | A student (or their agent) can create exercises for themselves; they are assigned to them automatically and visible to them and the teacher only. |
| **Assignments** | An exercise given to a student, with an optional due date and note. `assigned` → `submitted` (open answers wait for the teacher) → `completed`. |
| **Attempts** | A student's answers. Multiple choice and gap fill are graded at once (case, spacing, typographic quotes and final punctuation don't count); the result shows the right answers and explanations. Students can try again; every attempt is kept. Teachers grade open answers and can override automatic grades (`PATCH /v1/attempts/{id}`). Each answer keeps a copy of its item, so the history stays true when an exercise changes, and attempted exercises can't be deleted. |
| **Learning history** | Per student: progress by category (weakest first) and by skill (most mistakes first), the list of mistakes (question, answer given, right answer, explanation), and `GET /v1/students/{id}/context`, which bundles the profile, progress, recent mistakes, open assignments and recent attempts for an agent in one call. |
| **Action log** | Every change is logged: who, what (`exercise.created`, `attempt.submitted`, `key.revoked`, …), when, and the changed fields. Teachers read it at `GET /v1/events`. |

### How agents fit in

1. **Teacher's agent** (teacher's key): reads a student's context, picks the skills they keep getting wrong, writes
   an exercise with distractors drawn from their real mistakes, and creates it with `assign_to` and a due date. It
   can also go through `GET /v1/attempts?pending=true` and grade open answers.
2. **Student's agent** (student's key): reads `GET /v1/students/me/context`, makes extra practice for the student
   (assigned to them automatically), and submits the student's answers.

### Endpoints

| | |
|---|---|
| `GET /v1/me` · `GET/POST /v1/me/keys` · `DELETE /v1/keys/{id}` | The caller and their keys |
| `GET/POST /v1/students` · `GET/PATCH/DELETE /v1/students/{id}` · `GET/POST /v1/students/{id}/keys` | Students (`{id}` may be `me`) |
| `GET /v1/students/{id}/context` · `…/progress` · `…/mistakes` | A student's learning history |
| `GET/POST /v1/categories` · `GET/PATCH/DELETE /v1/categories/{id}` | The category tree (`{id}` or slug; `?format=tree\|flat`) |
| `GET/POST /v1/exercises` · `GET/PATCH/DELETE /v1/exercises/{id}` · `POST /v1/exercises/import` | Exercises (`{id}` or slug); importing quiz files |
| `POST /v1/exercises/{id}/assignments` · `GET /v1/assignments` · `GET/PATCH/DELETE /v1/assignments/{id}` | Assignments |
| `POST /v1/exercises/{id}/attempts` · `GET /v1/attempts` · `GET/PATCH /v1/attempts/{id}` | Attempts and review |
| `GET /v1/events` | The action log (teachers) |

Lists are paged with `limit` and `offset` and return `{items, next_offset}`. Errors are always
`{"error": "not_found", "message": "…"}`.

### Importing quiz files

`POST /v1/exercises/import?parent=grammar` takes a quiz file as lesson tools and AI assistants write it:

```json
{
  "schemaVersion": "1.0", "language": "en", "learnerL1": "pl",
  "quizzes": [{
    "id": "cleft-c1", "title": "Cleft sentences", "topic": "cleft-sentences", "level": "C1",
    "description": "It-clefts, wh-clefts, all-clefts and reversed clefts.",
    "questions": [{
      "id": "q1", "type": "multiple_choice", "skill": "wh-cleft",
      "prompt": "___ I really need right now is a long holiday.",
      "options": [{"id": "a", "text": "That"}, {"id": "c", "text": "What"}], "correctOptionId": "c",
      "hint": "…", "explanation": "…", "l1Note": "…"
    }]
  }]
}
```

Each quiz becomes an exercise in the category whose slug is its `topic` (created under `parent` if missing). `level`
can be a range (`C1-C2`). Question types are `multiple_choice`, `gap_fill` (with `answers`) and `open`. Importing
the same quiz `id` again updates that exercise. One invalid quiz imports nothing.

## Quick start

You need Rust (stable) and Postgres. `docker compose up -d` starts Postgres and [Mailpit](http://localhost:8025),
which catches outgoing e-mails.

```sh
cp .env.example .env && set -a && . ./.env && set +a
cargo run -- create-key you@example.com --teacher   # prints a teacher key
cargo run                                           # http://localhost:8080/docs
```

```sh
KEY=ecm_u_…; H="authorization: Bearer $KEY"; J='content-type: application/json'
curl -s localhost:8080/v1/categories -H "$H" -H "$J" -d '{"name": "Grammar"}'
curl -s 'localhost:8080/v1/exercises/import?parent=grammar' -H "$H" -H "$J" --data-binary @quizzes.json
curl -s localhost:8080/v1/students -H "$H" -H "$J" \
  -d '{"email": "ola@example.com", "name": "Ola", "level": "C1", "native_language": "pl"}'   # e-mails Ola a key
```

### Commands

| Command | What it does |
|---|---|
| `ecm` / `ecm serve` | Run the API. Applies migrations and makes `TEACHER_EMAILS` teachers at startup. |
| `ecm create-key <email> [--teacher]` | Print a new key for a user, creating them (as a student, or a teacher) if needed |
| `ecm migrate` | Apply migrations only |
| `ecm openapi` | Print the OpenAPI document |

### Tests

Tests run against a real Postgres. `#[sqlx::test]` creates a fresh database per test, so the role needs `CREATEDB`:

```sh
DATABASE_URL=postgres://ecm:ecm@localhost:5432/ecm cargo test
cargo fmt --check && cargo clippy --all-targets -- -D warnings
```

## Configuration

| Variable | |
|---|---|
| `DATABASE_URL` | Required |
| `PORT` | Default `8080` |
| `PUBLIC_URL` | Public base URL, used in e-mails and the OpenAPI document |
| `TEACHER_EMAILS` | Comma-separated. These users become teachers at startup; a teacher who never had a key gets one by e-mail. |
| `SMTP_HOST`, `SMTP_PORT`, `SMTP_USERNAME`, `SMTP_PASSWORD` | E-mail server. Port `465` (default) uses TLS, other ports STARTTLS. |
| `SMTP_URL` | Alternative to the above, e.g. `smtp://localhost:1025` for Mailpit |
| `MAIL_FROM` | Default `ECM <SMTP_USERNAME>` |
| `RATE_LIMIT_PER_MINUTE` | Requests per key per minute (bursts up to it, refilled evenly), default `600`; `0` turns it off. Beyond it: 429 with `Retry-After` |

Without SMTP, e-mails are only logged; their bodies (which can contain keys) appear only at `RUST_LOG=debug`.

## Deployment

Pushes to `main` run CI. When CI passes, **Build and deploy** pushes the image to GHCR and applies `k8s.yaml` to k3s
over SSH (namespace `ecm`: Postgres StatefulSet, API Deployment, Traefik Ingress with a cert-manager certificate).
The API keeps nothing on disk, so deploys roll over without downtime. Back up the Postgres volume.

Every Monday at 03:37 UTC the workflow also rebuilds `main` from scratch (newest base images, Alpine packages and
Rust toolchain, no layer cache) and deploys it, so security fixes land without a code change. Images are tagged
`<commit>-<run number>`, so each rebuild is pulled. GitHub pauses scheduled workflows after 60 days without commits;
re-enable it under Actions. Run **Build and deploy** by hand to rebuild at any time.

Repository settings → Secrets and variables → Actions:

| Secret | |
|---|---|
| `VPS_HOST`, `VPS_SSH_KEY` | As for the other projects |
| `POSTGRES_PASSWORD` | e.g. `openssl rand -hex 24`. It is set when the database is first created, so don't change it later. |
| `TEACHER_EMAILS` | Your e-mail (kept as a secret so it stays out of the repository) |
| `SMTP_PASSWORD` | Gmail app password. Empty turns e-mail off. |

| Variable | |
|---|---|
| `API_HOST` | e.g. `ecm.walczaki.com`, with DNS pointing at the VPS |
| `SMTP_USERNAME` | e.g. `you@gmail.com` |
| `SMTP_HOST`, `MAIL_FROM` | Optional; default `smtp.gmail.com` and `ECM <SMTP_USERNAME>` |

For Gmail as the SMTP server, create an app password at https://myaccount.google.com/apppasswords (2-Step
Verification must be on) and use its 16 letters, without spaces, as `SMTP_PASSWORD`.

The first deploy creates your teacher account and e-mails you its key. Without e-mail, create one on the server:

```sh
kubectl -n ecm exec deploy/api -- /ecm create-key you@example.com --teacher
```

If the pod cannot pull the image, make the `ecm` package public under GitHub → Packages → ecm → Package settings.

## Not yet

- Sign-in with Google, so students can register and join on their own.
