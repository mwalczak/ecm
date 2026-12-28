# ECM

An API for learning English, built for **AI agents**: a teacher keeps a tree of what there is to learn, exercises are
assigned to students, every answer is kept, and agents (the teacher's or the students' own) read each student's
history and mistakes to prepare better exercises for the next lesson. There is no frontend yet. Clients and agents
read the OpenAPI document.

Rust · Axum · SQLx · Postgres 17 · a small distroless image. Same foundations as [PMO](https://github.com/mwalczak/pmo).

- **API docs:** `https://<API_HOST>/` (→ `/docs`) · **OpenAPI:** `https://<API_HOST>/openapi.json`
- **For AI agents:** two skills, each served at `https://<API_HOST>/skills/<name>/SKILL.md` with the API's address
  (`PUBLIC_URL`) filled in:
  - [`ecm-teacher`](.claude/skills/ecm-teacher/SKILL.md), for a teacher's key: analyse students, write and assign
    exercises, grade open answers.
  - [`ecm-student`](.claude/skills/ecm-student/SKILL.md), for a student's key: do assigned exercises and readings,
    check the answers and go through mistakes, practise vocabulary.
  - [`ecm-lesson-prep`](.claude/skills/ecm-lesson-prep/SKILL.md), the original address, is now an index pointing to
    both.
  It covers teachers' agents and students' own tutoring agents

## Concepts

| | |
|---|---|
| **Users** | `teacher` (manages students, categories, exercises; assigns and reviews) or `student`. Teachers set with `TEACHER_EMAILS` are made at startup; any teacher can add students and make a student a teacher (or back). People can also sign in with Google in the web app: known users by their e-mail, and anyone else joins as a new student (unless `OPEN_REGISTRATION=false`). |
| **Keys** | `Authorization: Bearer ecm_u_…`. Only their SHA-256 is stored. People get their first key by e-mail when the teacher adds them, or by signing in with Google (`POST /v1/auth/google`), which gives a "web sign-in" key that expires after 30 days (`expires_at`); signing out revokes it. Everyone can create more keys (one per AI agent; these don't expire) and revoke their own. Each key is rate limited (`RATE_LIMIT_PER_MINUTE`). |
| **Students** | `level` (CEFR A1–C2, set by the teacher), `native_language` (e.g. `pl`), `goals`, and the teacher's `notes` (never shown to the student). Students see and edit only themselves (`/v1/students/me`); they can't change their level. |
| **Categories** | The teacher's tree: Grammar › Conditionals, Vocabulary › Work, Listening… Each has a `slug` (used by agents), a position among its siblings, and `levels`: what it covers at each CEFR level, e.g. `{"B1": "First and second conditional", "C1": "Mixed conditionals, inversion"}`. |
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
| `GET /v1/info` | The API's public URLs: base, docs, OpenAPI, the agents' guide (no key needed) |
| `GET /v1/auth/config` · `POST /v1/auth/google` | Sign-in with Google for web apps (no key needed) |
| `GET /v1/me` · `GET/POST /v1/me/keys` · `DELETE /v1/keys/{id}` | The caller and their keys |
| `GET/POST /v1/students` · `GET/PATCH/DELETE /v1/students/{id}` · `GET/POST /v1/students/{id}/keys` | Students (`{id}` may be `me`) |
| `GET /v1/teachers` · `PUT /v1/users/{id}/role` | Teachers; making a student a teacher or back (teachers only; not your own role, not `TEACHER_EMAILS` teachers) |
| `GET/POST /v1/links` · `PATCH/DELETE /v1/links/{id}` | Links teachers share: with a category and levels, for teachers only, all students or selected students; each page once. Students list the links shared with them |
| `GET/POST /v1/groups` · `GET/PATCH/DELETE /v1/groups/{id}` · `POST /v1/groups/{id}/members` · `PATCH/DELETE /v1/groups/{id}/members/{student_id}` | Groups of students; pause a member (optionally until a date). Assignments (`group_ids`), new exercises (`assign_to_groups`) and links (`group_ids`) reach a group's members who aren't paused at that moment |
| `GET /v1/students/{id}/context` · `…/progress` · `…/mistakes` | A student's learning history |
| `GET/POST /v1/categories` · `GET/PATCH/DELETE /v1/categories/{id}` | The category tree (`{id}` or slug; `?format=tree\|flat`) |
| `GET/POST /v1/exercises` · `GET/PATCH/DELETE /v1/exercises/{id}` | Exercises (`{id}` or slug) |
| `POST /v1/exercises/{id}/assignments` · `GET /v1/assignments` · `GET/PATCH/DELETE /v1/assignments/{id}` | Assignments |
| `POST /v1/exercises/{id}/attempts` · `GET /v1/attempts` · `GET/PATCH /v1/attempts/{id}` | Attempts and review |
| `GET/POST /v1/flashcards` · `PATCH/DELETE /v1/flashcards/{id}` · `GET /v1/flashcards/topics` | Flash cards shared by everyone, by topic and level. Teachers add up to 1000 at a time; sending a card again (same topic and front) updates it |
| `POST /v1/flashcards/draw` · `POST /v1/flashcards/{id}/reviews` · `GET/POST /v1/flashcards/trainings` · `DELETE /v1/flashcards/trainings/{id}` | Training: draw cards by topic, level and how well you know them; record each answer; save your own trainings |
| `GET /v1/events` | The action log (teachers) |

Lists are paged with `limit` and `offset` and return `{items, next_offset}`. Errors are always
`{"error": "not_found", "message": "…"}`.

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

| `GOOGLE_CLIENT_ID` | OAuth client ID for sign-in with Google (see below). Without it, `POST /v1/auth/google` answers 503 and `GET /v1/auth/config` returns `null` |
| `OPEN_REGISTRATION` | `true` (default): someone unknown who signs in with Google joins as a student. `false`: only users the teacher added (403 for others) |
| `WELCOME_EMAILS` | `true` (default): a student added by a teacher (unless `send_key` is false), and a teacher from `TEACHER_EMAILS` without a key, get an e-mail with a key. `false`: no welcome e-mails; people sign in with Google |

Without SMTP, e-mails are only logged; their bodies (which can contain keys) appear only at `RUST_LOG=debug`.

## Deployment

Pushes to `main` run CI. When CI passes, **Build and deploy** pushes the image to GHCR and applies `k8s.yaml` to k3s
over SSH (namespace `ecm`: Postgres StatefulSet, API Deployment, Traefik Ingress with a cert-manager certificate).
The API keeps nothing on disk, so deploys roll over without downtime. See [Backups](#backups).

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
| `API_HOST` | e.g. `api.connectenglishmethod.com`, with DNS pointing at the VPS |
| `SMTP_USERNAME` | e.g. `you@gmail.com` |
| `SMTP_HOST`, `MAIL_FROM` | Optional; default `smtp.gmail.com` and `ECM <SMTP_USERNAME>` |
| `GOOGLE_CLIENT_ID` | Optional; turns on sign-in with Google (it isn't secret) |
| `OPEN_REGISTRATION` | Not read for now: the deploy workflow keeps registration open. To close it, set `OPEN_REGISTRATION: 'false'` in `.github/workflows/deploy.yml` |
| `WELCOME_EMAILS` | `true` (default): students a teacher adds, and new teachers, get an e-mail with a key. The deploy sets `false` for now: they sign in with Google instead |

For Gmail as the SMTP server, create an app password at https://myaccount.google.com/apppasswords (2-Step
Verification must be on) and use its 16 letters, without spaces, as `SMTP_PASSWORD`.

### Backups

Every night at 4:00 (Warsaw) the CronJob `backup` copies the database to two
[restic](https://restic.net) repositories and checks them:

- `/mnt/backup/ecm` on the server's second disk, for mistakes, bad updates and a failure of the system disk,
- `ecm` in the bucket `walczaki-backup` in Cloudflare R2, encrypted, for when the whole server is lost.

Each keeps 14 daily, 8 weekly, 12 monthly and 10 yearly copies. The secrets are not in the
copies, also not `KEY_SECRET`, which is only on the server: with another one, everyone resets their agent key.

The keys to R2 and the password of the copies there are in the secret `backup-r2`, made by hand as described in
[garden](https://github.com/mwalczak/garden#backups), here in the namespace `ecm`. **Without the password the copies in
R2 can't be read.** Without the secret, only the copy on the server is made.

The workflow **Backups** fails when the last good copy is over a day old, so GitHub sends an e-mail. Started by hand, it
makes a copy right away.

The disk is mounted at `/mnt/backup` by its line in `/etc/fstab`, and shared with `garden` and `dobre-mleko`. When it isn't
mounted, copies fail instead of filling the system disk. A new server needs such a disk and the directory
`/mnt/backup/ecm` (`sudo mkdir`) before its first copy.

To restore, on the server:

```sh
kubectl -n ecm create job --from=cronjob/backup before-restore     # keep the present state too
kubectl -n ecm wait --for=condition=complete job/before-restore --timeout=1h
kubectl -n ecm logs job/before-restore                             # lists the copies: pick an ID

kubectl -n ecm scale deployment/api --replicas=0
kubectl -n ecm wait --for=delete pod -l app=api
kubectl -n ecm create job --from=cronjob/restore restore --dry-run=client -o yaml |
  sed 's/value: latest/value: 1a2b3c4d/' | kubectl apply -f -         # the ID; `latest` would be the copy just made
kubectl -n ecm wait --for=condition=complete job/restore --timeout=1h
kubectl -n ecm scale deployment/api --replicas=1
kubectl -n ecm delete job before-restore restore
```

To take the copy from R2, where the IDs differ, also add `-e 's/value: server/value: r2/'` to `sed` (and `-e` before the
other expression). The job `before-restore` lists the copies of both. On a new server skip that job and take
`latest`, before the first nightly copy.

The database is replaced whole or not at all, and only while the API is stopped.

### Sign-in with Google

In [Google Cloud Console](https://console.cloud.google.com/), in a project of your choice, open **Google Auth
Platform**:

1. **Branding**: app name (e.g. ECM) and support e-mail. **Audience**: External, then **Publish app** (while it is in
   Testing, only the listed test users can sign in). The default scopes (`openid`, `email`, `profile`) are all ECM
   needs, so Google doesn't need to verify the app.
2. **Clients → Create client**: type **Web application**. **Authorized JavaScript origins**: the web app's origin,
   e.g. `https://<WEB_HOST>`, and `http://localhost:5173` for development. No redirect URIs; the client secret isn't
   used.
3. Copy the client ID (`….apps.googleusercontent.com`) into the repository variable `GOOGLE_CLIENT_ID` (or `.env`
   locally) and deploy.

The web app reads the client ID from `GET /v1/auth/config`, shows Google's button, and posts the returned ID token to
`POST /v1/auth/google`. ECM checks its signature against Google's published keys (cached per their `Cache-Control`),
the issuer, the audience (`GOOGLE_CLIENT_ID`), the expiry and that the e-mail is verified.

The first deploy creates your teacher account and e-mails you its key. Without e-mail, create one on the server:

```sh
kubectl -n ecm exec deploy/api -- /ecm create-key you@example.com --teacher
```

If the pod cannot pull the image, make the `ecm` package public under GitHub → Packages → ecm → Package settings.
