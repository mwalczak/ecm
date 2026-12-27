use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use ecm::{
    AppState, auth,
    events::Actor,
    google::GoogleAuth,
    mail::{Mail, Mailer},
};
use http_body_util::BodyExt;
use jsonwebtoken::{
    Algorithm, EncodingKey, Header, encode,
    jwk::{Jwk, JwkSet},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

struct TestApp {
    router: Router,
    state: AppState,
    mails: Arc<Mutex<Vec<Mail>>>,
}

impl TestApp {
    fn new(db: PgPool) -> Self {
        Self::with_registration(db, true)
    }

    /// With sign-in with Google, checked against the test key, and joining open or closed.
    fn with_registration(db: PgPool, open_registration: bool) -> Self {
        let mails = Arc::new(Mutex::new(Vec::new()));
        let state = AppState {
            db,
            mailer: Arc::new(Mailer::Memory(mails.clone())),
            public_url: Some("https://ecm.test".to_owned()),
            rate_limiter: Arc::new(ecm::ratelimit::RateLimiter::new(0)),
            google: Some(Arc::new(GoogleAuth::with_keys(CLIENT_ID.to_owned(), test_jwks()))),
            open_registration,
            welcome_emails: true,
            teacher_emails: vec!["boss@example.com".to_owned()],
            sealer: ecm::sealed::Sealer::new([1; 32]),
        };
        Self { router: ecm::app(state.clone()), state, mails }
    }

    async fn teacher(&self) -> String {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, email, name, role) VALUES ($1, 'teacher@example.com', 'Ms Smith', 'teacher')
             RETURNING id",
        )
        .bind(Uuid::now_v7())
        .fetch_one(&self.state.db)
        .await
        .unwrap();
        let mut db = self.state.db.acquire().await.unwrap();
        auth::create_key(&mut db, id, None, Actor::System).await.unwrap().key
    }

    /// Adds a student through the API; returns (id, key from the welcome e-mail).
    async fn student(&self, teacher: &str, email: &str, body: Value) -> (String, String) {
        let mut body = body;
        body["email"] = email.into();
        let (s, student) = self.post("/v1/students", teacher, body).await;
        assert_eq!(s, StatusCode::CREATED, "{student}");
        let mail = self.mails.lock().unwrap().pop().expect("a welcome e-mail");
        assert_eq!(mail.to, email);
        (student["id"].as_str().unwrap().to_owned(), mailed_key(&mail))
    }

    async fn call(&self, method: Method, path: &str, key: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(key) = key {
            req = req.header("authorization", format!("Bearer {key}"));
        }
        let req = match body {
            Some(b) => req.header("content-type", "application/json").body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .unwrap();
        let res = self.router.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        let value =
            serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, value)
    }

    async fn get(&self, path: &str, key: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, Some(key), None).await
    }
    async fn post(&self, path: &str, key: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(key), Some(body)).await
    }
    async fn patch(&self, path: &str, key: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PATCH, path, Some(key), Some(body)).await
    }
    async fn delete(&self, path: &str, key: &str) -> (StatusCode, Value) {
        self.call(Method::DELETE, path, Some(key), None).await
    }

    /// Grammar › Conditionals.
    async fn categories(&self, teacher: &str) {
        let (s, c) = self.post("/v1/categories", teacher, json!({ "name": "Grammar" })).await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
        let (s, c) = self
            .post(
                "/v1/categories",
                teacher,
                json!({ "parent": "grammar", "name": "Conditionals", "levels": { "c1": "Mixed conditionals", "B1": "First and second" } }),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{c}");
    }
}

const CLIENT_ID: &str = "test-client.apps.googleusercontent.com";
/// Stands in for Google's signing key.
const TEST_KEY: &[u8] = include_bytes!("fixtures/test-google-key.pem");

fn test_jwks() -> JwkSet {
    let key = EncodingKey::from_rsa_pem(TEST_KEY).unwrap();
    let mut jwk = Jwk::from_encoding_key(&key, Algorithm::RS256).unwrap();
    jwk.common.key_id = Some("test-kid".to_owned());
    JwkSet { keys: vec![jwk] }
}

/// A Google ID token for `email`, signed with the test key; `changes` overrides claims.
fn id_token(email: &str, changes: Value) -> String {
    let now = chrono::Utc::now().timestamp();
    let mut claims = json!({
        "iss": "https://accounts.google.com", "aud": CLIENT_ID, "sub": format!("google-{email}"),
        "email": email, "email_verified": true, "name": "Ola Nowak", "iat": now, "exp": now + 3600,
    });
    for (k, v) in changes.as_object().unwrap() {
        claims[k] = v.clone();
    }
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test-kid".to_owned());
    encode(&header, &claims, &EncodingKey::from_rsa_pem(TEST_KEY).unwrap()).unwrap()
}

/// A token for `email` carrying the signature of a token for someone else.
fn forged(email: &str) -> String {
    let real = id_token("someone@example.com", json!({}));
    let wanted = id_token(email, json!({}));
    let (signature, payload) = (real.rsplit('.').next().unwrap(), wanted.rsplit_once('.').unwrap().0);
    format!("{payload}.{signature}")
}

/// The key in a welcome e-mail.
fn mailed_key(mail: &Mail) -> String {
    mail.body.split_whitespace().find(|w| w.starts_with("ecm_u_")).unwrap().to_owned()
}

fn exercise_body(assign_to: &[&str]) -> Value {
    json!({
        "category": "conditionals",
        "slug": "mixed-c1",
        "level": "C1",
        "title": "Mixed conditionals",
        "l1": "PL",
        "rationale": "Keeps using 'would' in the if-clause",
        "items": [
            {
                "type": "multiple_choice", "skill": "mixed-conditional",
                "prompt": "If I ___ the job, I would be in Berlin now.",
                "options": [{ "text": "took" }, { "text": "had taken" }, { "text": "would take" }],
                "correct_option_id": "b", "hint": "The if-part is about the past.",
                "explanation": "Past condition: had + past participle.", "l1_note": "Polish uses one form for both."
            },
            {
                "type": "gap_fill", "skill": "Mixed-Conditional",
                "prompt": "If she ___ (not miss) the train, she would be here.",
                "answers": ["hadn't missed", "had not missed"]
            },
            { "id": "free", "type": "open", "skill": "mixed-conditional", "prompt": "Write about a past decision." }
        ],
        "assign_to": assign_to,
        "due_on": "2026-12-10",
        "note": "Before Thursday"
    })
}

#[sqlx::test]
async fn public_routes_and_auth(db: PgPool) {
    let app = TestApp::new(db);
    let (s, body) = app.call(Method::GET, "/healthz", None, None).await;
    assert_eq!((s, body), (StatusCode::OK, json!("ok")));
    let (s, doc) = app.call(Method::GET, "/openapi.json", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(doc["servers"][0]["url"], "https://ecm.test");
    assert!(doc["paths"]["/v1/students/{id}/context"]["get"].is_object());
    let (s, _) = app.call(Method::GET, "/", None, None).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "the root leads to the docs");
    let guide = async |name: &str| {
        let (s, text) = app.call(Method::GET, &format!("/skills/{name}/SKILL.md"), None, None).await;
        assert_eq!(s, StatusCode::OK, "{name}");
        let text = text.as_str().unwrap().to_owned();
        assert!(text.starts_with(&format!("---\nname: {name}\n")));
        assert!(!text.contains("<ECM_URL>"), "{name} names this server");
        text
    };
    let index = guide("ecm-lesson-prep").await;
    assert!(index.contains("https://ecm.test/skills/ecm-teacher/SKILL.md"));
    assert!(index.contains("https://ecm.test/skills/ecm-student/SKILL.md"));
    let teacher = guide("ecm-teacher").await;
    assert!(teacher.contains("at `https://ecm.test` (docs: `https://ecm.test/docs`"));
    assert!(teacher.contains("## 4. Assign") && teacher.contains("## 5. Review"));
    let student = guide("ecm-student").await;
    assert!(student.contains("## 4. Check") && student.contains("## 3. Readings"));

    let (s, info) = app.call(Method::GET, "/v1/info", None, None).await;
    assert_eq!(s, StatusCode::OK, "no key needed");
    assert_eq!(
        info,
        json!({
            "api_url": "https://ecm.test",
            "docs_url": "https://ecm.test/docs",
            "openapi_url": "https://ecm.test/openapi.json",
            "agent_guide_url": "https://ecm.test/skills/ecm-lesson-prep/SKILL.md",
            "teacher_guide_url": "https://ecm.test/skills/ecm-teacher/SKILL.md",
            "student_guide_url": "https://ecm.test/skills/ecm-student/SKILL.md",
            "welcome_emails": true,
        })
    );

    let (s, body) = app.call(Method::GET, "/v1/me", None, None).await;
    assert_eq!((s, body["error"].as_str()), (StatusCode::UNAUTHORIZED, Some("unauthorized")));
    let (s, _) = app.get("/v1/me", "ecm_u_nope").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn teacher_adds_students_who_see_only_themselves(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (ola_id, ola) = app
        .student(
            &teacher,
            "ola@example.com",
            json!({ "name": "Ola", "level": "C1", "native_language": "PL", "goals": "Job interviews", "notes": "Shy" }),
        )
        .await;
    let (piotr_id, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;

    let (_, me) = app.get("/v1/me", &ola).await;
    assert_eq!(me["role"], "student");
    assert_eq!(me["level"], "C1");
    assert_eq!(me["native_language"], "pl");
    let (_, me) = app.get("/v1/me", &teacher).await;
    assert_eq!(me["role"], "teacher");
    assert!(me.get("level").is_none());

    let (_, list) = app.get("/v1/students?level=C1", &teacher).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(list["items"][0]["notes"], "Shy");
    let (_, list) = app.get("/v1/students?q=PIOTR", &teacher).await;
    assert_eq!(list["items"][0]["id"], piotr_id.as_str());

    // Students: themselves only, without the teacher's notes.
    let (s, _) = app.get("/v1/students", &ola).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, me) = app.get("/v1/students/me", &ola).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(me["id"], ola_id.as_str());
    assert!(me.get("notes").is_none());
    let (s, _) = app.get(&format!("/v1/students/{piotr_id}"), &ola).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = app.get(&format!("/v1/students/{ola_id}/context"), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Students edit their own profile, but not their level or the notes.
    let (s, me) = app.patch("/v1/students/me", &ola, json!({ "goals": "IELTS 7.5", "name": "Aleksandra" })).await;
    assert_eq!(s, StatusCode::OK, "{me}");
    assert_eq!((me["goals"].as_str(), me["name"].as_str()), (Some("IELTS 7.5"), Some("Aleksandra")));
    let (s, _) = app.patch("/v1/students/me", &ola, json!({ "level": "C2" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, st) = app.patch(&format!("/v1/students/{ola_id}"), &teacher, json!({ "level": "C2" })).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((st["level"].as_str(), st["notes"].as_str()), (Some("C2"), Some("Shy")), "notes kept");

    // Same e-mail twice; invalid input.
    let (s, _) = app.post("/v1/students", &teacher, json!({ "email": "OLA@example.com" })).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = app.post("/v1/students", &teacher, json!({ "email": "nope" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) =
        app.post("/v1/students", &teacher, json!({ "email": "x@example.com", "native_language": "polish" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Keys for agents.
    let (s, key) = app.post("/v1/me/keys", &ola, json!({ "name": "claude agent" })).await;
    assert_eq!(s, StatusCode::CREATED);
    let agent = key["key"].as_str().unwrap();
    let (s, _) = app.get("/v1/students/me/context", agent).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app.delete(&format!("/v1/keys/{}", key["id"].as_str().unwrap()), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "not piotr's key");
    let (s, _) = app.delete(&format!("/v1/keys/{}", key["id"].as_str().unwrap()), &ola).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app.get("/v1/me", agent).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // One agent key: resetting revokes every key that doesn't expire (here the one Ola was given) for a new one.
    let (_, other) = app.post("/v1/me/keys", &ola, json!({ "name": "old agent" })).await;
    let other = other["key"].as_str().unwrap().to_owned();
    // The agent key is made the first time and shown again each time; resetting replaces it.
    let (s, first) = app.get("/v1/me/agent-key", &other).await;
    assert_eq!(s, StatusCode::OK, "{first}");
    assert_eq!(first["name"], "agent key");
    let first_key = first["key"].as_str().unwrap().to_owned();
    let (_, again) = app.get("/v1/me/agent-key", &first_key).await;
    assert_eq!((again["id"].clone(), again["key"].as_str()), (first["id"].clone(), Some(first_key.as_str())));
    let (s, reset) = app.post("/v1/me/agent-key", &other, json!({})).await;
    assert_eq!(s, StatusCode::CREATED, "{reset}");
    assert_eq!(reset["name"], "agent key");
    let fresh = reset["key"].as_str().unwrap();
    let (_, shown) = app.get("/v1/me/agent-key", fresh).await;
    assert_eq!(shown["key"].as_str(), Some(fresh));
    for old in [ola.as_str(), other.as_str(), first_key.as_str()] {
        let (s, _) = app.get("/v1/me", old).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    let (_, keys) = app.get("/v1/me/keys", fresh).await;
    let active: Vec<&str> = keys
        .as_array()
        .unwrap()
        .iter()
        .filter(|k| k["revoked_at"].is_null())
        .map(|k| k["name"].as_str().unwrap())
        .collect();
    assert_eq!(active, ["agent key"]);

    let (s, _) = app.delete(&format!("/v1/students/{piotr_id}"), &teacher).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app.get("/v1/me", &piotr).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
async fn category_tree(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (_, vocab) = app.post("/v1/categories", &teacher, json!({ "name": "Vocabulary", "position": -1 })).await;
    assert_eq!(vocab["slug"], "vocabulary");

    let (s, tree) = app.get("/v1/categories", &teacher).await;
    assert_eq!(s, StatusCode::OK);
    let roots: Vec<&str> = tree.as_array().unwrap().iter().map(|c| c["slug"].as_str().unwrap()).collect();
    assert_eq!(roots, ["vocabulary", "grammar"], "ordered by position");
    let conditionals = &tree[1]["children"][0];
    assert_eq!(conditionals["path"], "Grammar › Conditionals");
    assert_eq!(conditionals["levels"], json!({ "B1": "First and second", "C1": "Mixed conditionals" }));

    let (_, flat) = app.get("/v1/categories?format=flat", &teacher).await;
    assert_eq!(flat.as_array().unwrap().len(), 3);
    assert!(flat[0].get("children").is_none());

    // Moving under its own subtree is refused; moving elsewhere works.
    let (s, _) = app.patch("/v1/categories/grammar", &teacher, json!({ "parent": "conditionals" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, moved) = app.patch("/v1/categories/conditionals", &teacher, json!({ "parent": null })).await;
    assert_eq!((s, moved["path"].as_str()), (StatusCode::OK, Some("Conditionals")));

    let (s, _) = app.post("/v1/categories", &teacher, json!({ "name": "Grammar" })).await;
    assert_eq!(s, StatusCode::CONFLICT, "slug taken");
    let (s, _) = app.post("/v1/categories", &teacher, json!({ "name": "X", "levels": { "D1": "?" } })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (_, student) = app.student(&teacher, "ola@example.com", json!({})).await;
    let (s, _) = app.get("/v1/categories", &student).await;
    assert_eq!(s, StatusCode::OK, "students read the tree");
    let (s, _) = app.post("/v1/categories", &student, json!({ "name": "Mine" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    let (s, _) = app.delete("/v1/categories/vocabulary", &teacher).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
}

#[sqlx::test]
async fn exercise_attempt_review_and_history(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "level": "C1" })).await;
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;

    // Private: only for Ola (a library exercise is for everyone, see `library`).
    let mut body = exercise_body(&[&ola_id]);
    body["shared"] = false.into();
    let (s, exercise) = app.post("/v1/exercises", &teacher, body).await;
    assert_eq!(s, StatusCode::CREATED, "{exercise}");
    assert_eq!(exercise["shared"], false);
    assert_eq!(exercise["category"]["path"], "Grammar › Conditionals");
    assert_eq!(exercise["l1"], "pl");
    assert_eq!(exercise["items"][0]["id"], "q1");
    assert_eq!(exercise["items"][0]["options"][1], json!({ "id": "b", "text": "had taken" }));
    assert_eq!(exercise["answers_hidden"], false, "teachers see answers");
    let id = exercise["id"].as_str().unwrap();

    // Invalid items are explained.
    let mut bad = exercise_body(&[]);
    bad["slug"] = Value::Null;
    bad["items"][0]["correct_option_id"] = "z".into();
    let (s, err) = app.post("/v1/exercises", &teacher, bad).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(err["message"].as_str().unwrap().contains("item \"q1\""), "{err}");

    // The student sees the exercise without answers; others don't see it at all.
    let (s, seen) = app.get("/v1/exercises/mixed-c1", &ola).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(seen["answers_hidden"], true);
    let q1 = &seen["items"][0];
    assert!(q1.get("correct_option_id").is_none() && q1.get("explanation").is_none() && q1.get("l1_note").is_none());
    assert_eq!(q1["hint"], "The if-part is about the past.", "hints are shown before answering");
    assert!(seen["items"][1].get("answers").is_none());
    let (s, _) = app.get(&format!("/v1/exercises/{id}"), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, list) = app.get("/v1/exercises", &piotr).await;
    assert_eq!(list["items"], json!([]));

    let (_, assignments) = app.get("/v1/assignments", &ola).await;
    let assignment = &assignments["items"][0];
    assert_eq!((assignment["status"].as_str(), assignment["due_on"].as_str()), (Some("assigned"), Some("2026-12-10")));
    assert_eq!(assignment["assigned_by"]["name"], "Ms Smith");

    // Submitting: graded at once, except the open answer.
    let (s, _) = app.post(&format!("/v1/exercises/{id}/attempts"), &piotr, json!({ "answers": [] })).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = app.post(&format!("/v1/exercises/{id}/attempts"), &teacher, json!({ "answers": [] })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = app
        .post(&format!("/v1/exercises/{id}/attempts"), &ola, json!({ "answers": [{ "item_id": "q9", "answer": "x" }] }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let answers = json!({ "answers": [
        { "item_id": "q1", "answer": "would take" },
        { "item_id": "q2", "answer": "Hadn\u{2019}t missed." },
        { "item_id": "free", "answer": "If I hadn't moved, I would be poorer." }
    ] });
    let (s, attempt) = app.post(&format!("/v1/exercises/{id}/attempts"), &ola, answers).await;
    assert_eq!(s, StatusCode::CREATED, "{attempt}");
    assert_eq!(attempt["score"], json!({ "correct": 1, "wrong": 1, "pending": 1, "total": 3 }));
    let q1 = &attempt["answers"][0];
    assert_eq!((q1["given"].as_str(), q1["correct"].as_bool()), (Some("would take"), Some(false)));
    assert_eq!(q1["expected"], json!(["had taken"]));
    assert_eq!(q1["l1_note"], "Polish uses one form for both.");
    assert_eq!(attempt["answers"][1]["correct"], true);
    assert_eq!(attempt["answers"][2]["correct"], Value::Null);
    assert_eq!(attempt["reviewed_at"], Value::Null);

    let (_, seen) = app.get(&format!("/v1/exercises/{id}"), &ola).await;
    assert_eq!(seen["answers_hidden"], false, "answers are shown after submitting");
    let (_, a) = app.get(&format!("/v1/assignments/{}", assignment["id"].as_str().unwrap()), &ola).await;
    assert_eq!((a["status"].as_str(), a["attempts"].as_i64()), (Some("submitted"), Some(1)));

    // Teacher's review queue; grading the open answer completes the assignment.
    let (_, queue) = app.get("/v1/attempts?pending=true", &teacher).await;
    assert_eq!(queue["items"].as_array().unwrap().len(), 1);
    let attempt_id = attempt["id"].as_str().unwrap();
    let (s, _) = app.patch(&format!("/v1/attempts/{attempt_id}"), &ola, json!({ "feedback": "great" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, reviewed) = app
        .patch(
            &format!("/v1/attempts/{attempt_id}"),
            &teacher,
            json!({ "answers": [{ "item_id": "free", "correct": true, "feedback": "Nice mixed conditional." }], "feedback": "Good work" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{reviewed}");
    assert_eq!(reviewed["score"], json!({ "correct": 2, "wrong": 1, "pending": 0, "total": 3 }));
    assert!(reviewed["reviewed_at"].is_string());
    let (_, queue) = app.get("/v1/attempts?pending=true", &teacher).await;
    assert_eq!(queue["items"], json!([]));
    let (_, a) = app.get(&format!("/v1/assignments/{}", assignment["id"].as_str().unwrap()), &ola).await;
    assert_eq!(a["status"], "completed");

    // History: progress, mistakes, and the agent context.
    let (_, progress) = app.get("/v1/students/me/progress", &ola).await;
    assert_eq!(progress["totals"], json!({ "correct": 2, "wrong": 1, "pending": 0, "total": 3 }));
    assert_eq!(progress["categories"][0]["category"]["slug"], "conditionals");
    assert_eq!(progress["categories"][0]["accuracy"], 0.67);
    assert_eq!(progress["skills"].as_array().unwrap().len(), 1, "skills group case-insensitively");
    assert_eq!(progress["skills"][0]["wrong"], 1);
    let (_, mistakes) = app.get(&format!("/v1/students/{ola_id}/mistakes?category=grammar"), &teacher).await;
    let mistakes = mistakes["items"].as_array().unwrap();
    assert_eq!(mistakes.len(), 1);
    assert_eq!(mistakes[0]["prompt"], "If I ___ the job, I would be in Berlin now.");
    assert_eq!(mistakes[0]["exercise"]["title"], "Mixed conditionals");
    let (_, none) = app.get(&format!("/v1/students/{ola_id}/mistakes?skill=articles"), &teacher).await;
    assert_eq!(none["items"], json!([]));

    let (s, context) = app.get(&format!("/v1/students/{ola_id}/context"), &teacher).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(context["student"]["level"], "C1");
    assert_eq!(context["recent_mistakes"].as_array().unwrap().len(), 1);
    assert_eq!(context["open_assignments"], json!([]));
    assert_eq!(context["recent_attempts"][0]["score"]["correct"], 2);

    // History stays: the attempted exercise can't be deleted, its items can still change.
    let (s, _) = app.delete(&format!("/v1/exercises/{id}"), &teacher).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = app
        .patch(&format!("/v1/exercises/{id}"), &teacher, json!({ "items": [{ "type": "open", "prompt": "New" }] }))
        .await;
    assert_eq!(s, StatusCode::OK);
    let (_, mistakes) = app.get("/v1/students/me/mistakes", &ola).await;
    assert_eq!(mistakes["items"][0]["prompt"], "If I ___ the job, I would be in Berlin now.", "answers keep a copy");

    // Assigning again keeps the existing assignment; the action log records it all.
    let (s, again) =
        app.post(&format!("/v1/exercises/{id}/assignments"), &teacher, json!({ "student_ids": [ola_id] })).await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(again[0]["id"], assignment["id"]);
    let (_, events) = app.get(&format!("/v1/events?student_id={ola_id}"), &teacher).await;
    let actions: Vec<&str> =
        events["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["attempt.reviewed", "attempt.submitted", "assignment.created", "user.created"]);
    let (s, _) = app.get("/v1/events", &ola).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[sqlx::test]
async fn students_make_their_own_exercises(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({})).await;
    let (piotr_id, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;

    let (s, _) = app.post("/v1/exercises", &ola, exercise_body(&[&piotr_id])).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only to themselves");
    let (s, exercise) = app.post("/v1/exercises", &ola, exercise_body(&[])).await;
    assert_eq!(s, StatusCode::CREATED, "{exercise}");
    assert_eq!(exercise["author"]["id"], ola_id.as_str());
    assert_eq!(exercise["answers_hidden"], false, "the author sees the answers");
    let id = exercise["id"].as_str().unwrap();

    let (_, mine) = app.get("/v1/assignments?student=me&status=open", &ola).await;
    assert_eq!(mine["items"][0]["exercise"]["id"], id, "assigned to the author");
    let (s, _) = app.get(&format!("/v1/exercises/{id}"), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, all) = app.get("/v1/exercises?author=me", &ola).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    let (_, teachers) = app.get(&format!("/v1/exercises?student={ola_id}&level=C1&category=grammar"), &teacher).await;
    assert_eq!(teachers["items"].as_array().unwrap().len(), 1, "the teacher sees it");

    let (s, _) = app.patch(&format!("/v1/exercises/{id}"), &ola, json!({ "title": "My conditionals" })).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = app.post(&format!("/v1/exercises/{id}/assignments"), &ola, json!({ "student_ids": [piotr_id] })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = app.delete(&format!("/v1/exercises/{id}"), &ola).await;
    assert_eq!(s, StatusCode::NO_CONTENT, "not attempted yet");
}

#[sqlx::test]
async fn sign_in_with_google(db: PgPool) {
    let app = TestApp::new(db);
    let (s, config) = app.call(Method::GET, "/v1/auth/config", None, None).await;
    assert_eq!((s, config), (StatusCode::OK, json!({ "google_client_id": CLIENT_ID })));
    let sign_in = |token: String| app.call(Method::POST, "/v1/auth/google", None, Some(json!({ "id_token": token })));

    // The teacher, by e-mail in any letter case.
    let teacher = app.teacher().await;
    let (s, body) = sign_in(id_token("Teacher@Example.com", json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!((body["me"]["role"].as_str(), body["me"]["name"].as_str()), (Some("teacher"), Some("Ms Smith")));
    assert_eq!(body["key"]["name"], "web sign-in");
    let expires: chrono::DateTime<chrono::Utc> = body["key"]["expires_at"].as_str().unwrap().parse().unwrap();
    assert!(expires > chrono::Utc::now() + chrono::TimeDelta::days(29));
    let (s, me) = app.get("/v1/me", body["key"]["key"].as_str().unwrap()).await;
    assert_eq!((s, me["role"].as_str()), (StatusCode::OK, Some("teacher")));

    // A student the teacher added keeps their profile.
    let (ola_id, _) = app.student(&teacher, "ola@example.com", json!({ "name": "Ola", "level": "B2" })).await;
    let (s, body) = sign_in(id_token("ola@example.com", json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["me"]["id"], ola_id.as_str());
    assert_eq!((body["me"]["name"].as_str(), body["me"]["level"].as_str()), (Some("Ola"), Some("B2")));
    let key = body["key"]["key"].as_str().unwrap().to_owned();
    let key_id = body["key"]["id"].as_str().unwrap().to_owned();
    let (_, keys) = app.get("/v1/me/keys", &key).await;
    let listed = keys.as_array().unwrap().iter().find(|k| k["id"] == key_id.as_str()).unwrap();
    assert!(listed["expires_at"].is_string());
    assert!(keys.as_array().unwrap().iter().any(|k| k["expires_at"].is_null()), "the welcome key doesn't expire");

    // Signing out revokes the key.
    let (s, _) = app.delete(&format!("/v1/keys/{key_id}"), &key).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = app.get("/v1/me", &key).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Someone new joins as a student, named after their Google account; signing in again finds them.
    let (s, body) = sign_in(id_token("new@gmail.com", json!({ "name": "Nowy Uczeń" }))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(body["me"]["role"], "student");
    assert_eq!(body["me"]["name"], "Nowy Uczeń");
    assert!(body["me"].get("level").is_none());
    let new_id = body["me"]["id"].as_str().unwrap().to_owned();
    let (s, me) = app.get("/v1/students/me", body["key"]["key"].as_str().unwrap()).await;
    assert_eq!((s, me["id"].as_str()), (StatusCode::OK, Some(new_id.as_str())));
    let (_, again) = sign_in(id_token("NEW@gmail.com", json!({}))).await;
    assert_eq!(again["me"]["id"], new_id.as_str());
    let (_, events) = app.get("/v1/events?action=user.created", &teacher).await;
    let created = events["items"].as_array().unwrap().iter().find(|e| e["entity_id"] == new_id.as_str()).unwrap();
    assert_eq!(created["changes"]["via"], "google");

    // An expired key stops working.
    sqlx::query("UPDATE api_keys SET expires_at = now() - interval '1 minute' WHERE user_id = $1")
        .bind(Uuid::parse_str(&new_id).unwrap())
        .execute(&app.state.db)
        .await
        .unwrap();
    let (s, _) = app.get("/v1/me", body["key"]["key"].as_str().unwrap()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Tokens that must be refused.
    let hour_ago = chrono::Utc::now().timestamp() - 3600;
    for (token, why) in [
        (id_token("ola@example.com", json!({ "aud": "another-app" })), "another app"),
        (id_token("ola@example.com", json!({ "exp": hour_ago })), "expired"),
        (id_token("ola@example.com", json!({ "email_verified": false })), "verified"),
        (id_token("ola@example.com", json!({ "iss": "https://evil.example.com" })), "Google"),
        (forged("ola@example.com"), "signature"),
        ("not a token".to_owned(), "JWT"),
    ] {
        let (s, body) = sign_in(token).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{why}: {body}");
        assert!(body["message"].as_str().unwrap().contains(why), "{why}: {body}");
    }
}

#[sqlx::test]
async fn closed_registration(db: PgPool) {
    let app = TestApp::with_registration(db, false);
    let teacher = app.teacher().await;
    app.student(&teacher, "ola@example.com", json!({})).await;
    let sign_in = |email: &str| {
        app.call(Method::POST, "/v1/auth/google", None, Some(json!({ "id_token": id_token(email, json!({})) })))
    };
    let (s, body) = sign_in("stranger@gmail.com").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(body["message"].as_str().unwrap().contains("ask your teacher"), "{body}");
    let (s, _) = sign_in("ola@example.com").await;
    assert_eq!(s, StatusCode::OK, "known users still sign in");
}

#[sqlx::test]
async fn google_sign_in_off(db: PgPool) {
    let mut app = TestApp::new(db);
    app.state.google = None;
    app.router = ecm::app(app.state.clone());
    let (s, config) = app.call(Method::GET, "/v1/auth/config", None, None).await;
    assert_eq!((s, config), (StatusCode::OK, json!({ "google_client_id": null })));
    let token = id_token("ola@example.com", json!({}));
    let (s, body) = app.call(Method::POST, "/v1/auth/google", None, Some(json!({ "id_token": token }))).await;
    assert_eq!((s, body["error"].as_str()), (StatusCode::SERVICE_UNAVAILABLE, Some("unavailable")));
}

#[sqlx::test]
async fn teachers_promote_students_and_back(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (_, me) = app.get("/v1/me", &teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "name": "Ola", "level": "B2" })).await;
    let set_role = |id: String, key: String, role: &'static str| {
        let app = &app;
        async move {
            app.call(Method::PUT, &format!("/v1/users/{id}/role"), Some(&key), Some(json!({ "role": role }))).await
        }
    };

    // Students can't change roles or list teachers.
    let (s, _) = set_role(ola_id.clone(), ola.clone(), "teacher").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = app.get("/v1/teachers", &ola).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Promote Ola: she can now do what teachers do.
    let (s, user) = set_role(ola_id.clone(), teacher.clone(), "teacher").await;
    assert_eq!((s, user["role"].as_str()), (StatusCode::OK, Some("teacher")), "{user}");
    let (s, _) = app.get("/v1/students", &ola).await;
    assert_eq!(s, StatusCode::OK, "her existing key now acts as a teacher");
    let (_, teachers) = app.get("/v1/teachers", &ola).await;
    let names: Vec<&str> = teachers.as_array().unwrap().iter().map(|t| t["email"].as_str().unwrap()).collect();
    assert_eq!(names, ["teacher@example.com", "ola@example.com"], "by name: Ms Smith, Ola");
    let (s, err) = set_role(ola_id.clone(), ola.clone(), "student").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "nobody changes their own role: {err}");

    // A teacher from TEACHER_EMAILS can't be demoted in the app.
    let boss: Uuid = sqlx::query_scalar(
        "INSERT INTO users (id, email, role) VALUES ($1, 'BOSS@example.com', 'teacher') RETURNING id",
    )
    .bind(Uuid::now_v7())
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    let (_, teachers) = app.get("/v1/teachers", &teacher).await;
    assert_eq!(teachers[0]["from_config"], true, "{teachers}");
    let (s, err) = set_role(boss.to_string(), ola.clone(), "student").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(err["message"].as_str().unwrap().contains("TEACHER_EMAILS"));

    // Back to student: her profile and history are still there; the change is logged.
    let (s, user) = set_role(ola_id.clone(), me["id"].as_str().unwrap().to_owned(), "student").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "a user id is not a key: {user}");
    let (s, _) = set_role(ola_id.clone(), teacher.clone(), "student").await;
    assert_eq!(s, StatusCode::OK);
    let (_, student) = app.get(&format!("/v1/students/{ola_id}"), &teacher).await;
    assert_eq!(student["level"], "B2");
    let (_, events) = app.get(&format!("/v1/events?student_id={ola_id}&action=user.updated"), &teacher).await;
    let changes: Vec<&Value> = events["items"].as_array().unwrap().iter().map(|e| &e["changes"]["role"]).collect();
    assert_eq!(
        changes,
        [&json!({ "from": "teacher", "to": "student" }), &json!({ "from": "student", "to": "teacher" })]
    );
    let (s, _) = set_role(Uuid::now_v7().to_string(), teacher.clone(), "teacher").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn teachers_share_links(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "level": "B2" })).await;
    let (piotr_id, piotr) = app.student(&teacher, "piotr@example.com", json!({ "name": "Piotr" })).await;

    let bbc = json!({ "url": "https://www.bbc.co.uk/learningenglish/", "title": "BBC Learning English",
                      "description": "Short videos and grammar", "category": "conditionals",
                      "level": "B1", "level_max": "B2", "audience": "all_students" });
    let (s, link) = app.post("/v1/links", &teacher, bbc.clone()).await;
    assert_eq!(s, StatusCode::CREATED, "{link}");
    assert_eq!(link["shared_by"]["name"], "Ms Smith");
    assert_eq!(link["category"]["path"], "Grammar › Conditionals");
    assert_eq!((link["level"].as_str(), link["level_max"].as_str()), (Some("B1"), Some("B2")));
    let (s, dictionary) = app
        .post(
            "/v1/links",
            &teacher,
            json!({ "url": "https://dictionary.cambridge.org", "title": "Cambridge Dictionary" }),
        )
        .await;
    assert_eq!(
        (s, dictionary["audience"].as_str()),
        (StatusCode::CREATED, Some("teachers")),
        "teachers only by default"
    );
    let (s, podcast) = app
        .post(
            "/v1/links",
            &teacher,
            json!({ "url": "https://example.org/c1", "title": "C1 podcast", "level": "C1", "level_max": "C1",
                                              "audience": "selected_students", "student_ids": [ola_id, ola_id] }),
        )
        .await;
    assert_eq!((s, &podcast["level_max"]), (StatusCode::CREATED, &Value::Null), "C1–C1 is just C1");
    assert_eq!(podcast["students"].as_array().unwrap().len(), 1, "duplicates are ignored");

    // The same page, written differently, is already shared: the answer says where and by whom.
    let (s, err) =
        app.post("/v1/links", &teacher, json!({ "url": "http://BBC.co.uk/learningenglish#top", "title": "BBC" })).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let message = err["message"].as_str().unwrap();
    assert!(message.contains("in Grammar › Conditionals by Ms Smith"), "{message}");
    for bad in [
        json!({ "url": "bbc.com", "title": "x" }),
        json!({ "url": "https://a.org", "title": "x", "level_max": "B1" }),
        json!({ "url": "https://a.org", "title": "x", "level": "C1", "level_max": "B1" }),
        json!({ "url": "https://a.org", "title": "x", "audience": "selected_students" }),
        json!({ "url": "https://a.org", "title": "x", "audience": "selected_students", "student_ids": [Uuid::now_v7()] }),
    ] {
        let (s, _) = app.post("/v1/links", &teacher, bad).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    // Teachers see everything, filtered by category, level, audience or student; general links come last.
    let titles =
        |v: &Value| v.as_array().unwrap().iter().map(|l| l["title"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let (_, all) = app.get("/v1/links", &teacher).await;
    assert_eq!(titles(&all), ["BBC Learning English", "C1 podcast", "Cambridge Dictionary"]);
    let (_, grammar) = app.get("/v1/links?category=grammar", &teacher).await;
    assert_eq!(titles(&grammar), ["BBC Learning English"]);
    let (_, b2) = app.get("/v1/links?level=B2", &teacher).await;
    assert_eq!(titles(&b2), ["BBC Learning English", "Cambridge Dictionary"], "all-level links match every level");
    let (_, teachers_only) = app.get("/v1/links?audience=teachers", &teacher).await;
    assert_eq!(titles(&teachers_only), ["Cambridge Dictionary"]);
    let (_, olas) = app.get(&format!("/v1/links?student={ola_id}"), &teacher).await;
    assert_eq!(titles(&olas), ["BBC Learning English", "C1 podcast"]);

    // Students see links for all students and those shared with them, without the list of other students.
    let (s, theirs) = app.get("/v1/links", &ola).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(titles(&theirs), ["BBC Learning English", "C1 podcast"]);
    assert_eq!(theirs[1]["students"], json!([]), "students don't see who else got it");
    let (_, theirs) = app.get("/v1/links?audience=teachers", &ola).await;
    assert_eq!(titles(&theirs), ["BBC Learning English", "C1 podcast"], "students can't ask for teachers' links");
    let (_, pio) = app.get("/v1/links", &piotr).await;
    assert_eq!(titles(&pio), ["BBC Learning English"]);
    let (s, _) = app.post("/v1/links", &ola, json!({ "url": "https://x.org", "title": "x" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Share the podcast with Piotr instead; teachers-only for the BBC page; then delete. All logged.
    let (s, moved) = app
        .patch(
            &format!("/v1/links/{}", podcast["id"].as_str().unwrap()),
            &teacher,
            json!({ "student_ids": [piotr_id] }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{moved}");
    assert_eq!(moved["students"], json!([{ "id": piotr_id, "name": "Piotr" }]));
    let (_, theirs) = app.get("/v1/links", &ola).await;
    assert_eq!(titles(&theirs), ["BBC Learning English"]);
    let id = link["id"].as_str().unwrap();
    let (s, edited) = app
        .patch(
            &format!("/v1/links/{id}"),
            &teacher,
            json!({ "audience": "teachers", "category": null, "level": null, "level_max": null, "description": "" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{edited}");
    assert_eq!(
        (&edited["category"], &edited["level"], &edited["description"]),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    let (_, pio) = app.get("/v1/links", &piotr).await;
    assert_eq!(titles(&pio), ["C1 podcast"]);
    let (s, _) = app.patch(&format!("/v1/links/{id}"), &ola, json!({ "title": "x" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = app.delete(&format!("/v1/links/{id}"), &teacher).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, events) = app.get("/v1/events?entity=link", &teacher).await;
    let actions: Vec<&str> =
        events["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(
        actions,
        ["link.deleted", "link.updated", "link.updated", "link.created", "link.created", "link.created"]
    );
}

#[sqlx::test]
async fn groups_share_with_active_members(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "name": "Ola" })).await;
    let (piotr_id, _) = app.student(&teacher, "piotr@example.com", json!({ "name": "Piotr" })).await;
    let (kasia_id, kasia) = app.student(&teacher, "kasia@example.com", json!({ "name": "Kasia" })).await;
    let names = |v: &Value| {
        v["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
    };

    let (s, group) = app
        .post("/v1/groups", &teacher, json!({ "name": "Tuesday B2", "level": "B2", "student_ids": [ola_id, piotr_id] }))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{group}");
    assert_eq!((names(&group), group["active"].as_i64()), (vec!["Ola".to_owned(), "Piotr".to_owned()], Some(2)));
    let gid = group["id"].as_str().unwrap().to_owned();
    let (s, _) = app.post("/v1/groups", &teacher, json!({ "name": "tuesday b2" })).await;
    assert_eq!(s, StatusCode::CONFLICT, "names are unique, ignoring case");
    let (s, _) = app.get("/v1/groups", &ola).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Kasia joins; Piotr is on holiday until further notice, Kasia for two weeks.
    let (_, group) =
        app.post(&format!("/v1/groups/{gid}/members"), &teacher, json!({ "student_ids": [kasia_id, ola_id] })).await;
    assert_eq!(names(&group).len(), 3, "Ola, already in, isn't added twice");
    let member = |id: &str| format!("/v1/groups/{gid}/members/{id}");
    let (s, _) = app.patch(&member(&piotr_id), &teacher, json!({ "paused": true })).await;
    assert_eq!(s, StatusCode::OK);
    let in_two_weeks = (chrono::Utc::now().date_naive() + chrono::TimeDelta::days(14)).to_string();
    let (_, group) =
        app.patch(&member(&kasia_id), &teacher, json!({ "paused": true, "paused_until": in_two_weeks })).await;
    assert_eq!(group["active"], 1);
    assert_eq!(group["members"][0]["paused_until"], in_two_weeks, "Kasia comes first by name");
    let (s, _) = app.patch(&member(&kasia_id), &teacher, json!({ "paused": true, "paused_until": "2020-01-01" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a pause can't end in the past");

    // Assigning to the group reaches only the active member.
    let (s, exercise) = app.post("/v1/exercises", &teacher, exercise_body(&[])).await;
    assert_eq!(s, StatusCode::CREATED);
    let eid = exercise["id"].as_str().unwrap();
    let (s, made) =
        app.post(&format!("/v1/exercises/{eid}/assignments"), &teacher, json!({ "group_ids": [gid] })).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let students: Vec<&str> = made.as_array().unwrap().iter().map(|a| a["student"]["name"].as_str().unwrap()).collect();
    assert_eq!(students, ["Ola"]);
    let (_, kasias) = app.get("/v1/assignments", &kasia).await;
    assert_eq!(kasias["items"], json!([]), "paused students get nothing");

    // Back from holiday: Piotr gets the next one; a pause whose end date has passed ends by itself.
    app.patch(&member(&piotr_id), &teacher, json!({ "paused": false })).await;
    sqlx::query("UPDATE group_members SET paused_until = current_date - 1 WHERE student_id = $1")
        .bind(Uuid::parse_str(&kasia_id).unwrap())
        .execute(&app.state.db)
        .await
        .unwrap();
    let (_, group) = app.get(&format!("/v1/groups/{gid}"), &teacher).await;
    assert_eq!((group["active"].as_i64(), &group["members"][0]["paused"]), (Some(3), &json!(false)));
    let mut second = exercise_body(&[]);
    second["slug"] = "mixed-c1-again".into();
    second["assign_to_groups"] = json!([gid]);
    let (s, _) = app.post("/v1/exercises", &teacher, second).await;
    assert_eq!(s, StatusCode::CREATED);
    let (_, all) = app.get("/v1/assignments", &teacher).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 4, "1 from the first exercise, 3 from the second");

    // Links shared with a group reach its active members.
    let (s, link) = app
        .post("/v1/links", &teacher, json!({ "url": "https://example.org/x", "title": "For the group", "audience": "selected_students", "group_ids": [gid] }))
        .await;
    assert_eq!((s, link["students"].as_array().unwrap().len()), (StatusCode::CREATED, 3), "{link}");

    // Students can be found by group; deleting the group keeps what they got.
    let (_, olas) = app.get(&format!("/v1/groups?student={ola_id}"), &teacher).await;
    assert_eq!(olas.as_array().unwrap().len(), 1);
    let (s, _) = app.delete(&format!("/v1/groups/{gid}"), &teacher).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, theirs) = app.get("/v1/assignments", &ola).await;
    assert_eq!(theirs["items"].as_array().unwrap().len(), 2);
    let (_, events) = app.get(&format!("/v1/events?entity=group&student_id={piotr_id}"), &teacher).await;
    let actions: Vec<&str> =
        events["items"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["group.member_resumed", "group.member_paused", "group.member_added"]);
}

#[sqlx::test]
async fn students_mark_links_read(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "name": "Ola" })).await;
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;
    let (_, link) = app
        .post("/v1/links", &teacher, json!({ "url": "https://example.org/read", "title": "Read me", "audience": "selected_students", "student_ids": [ola_id] }))
        .await;
    let read = format!("/v1/links/{}/read", link["id"].as_str().unwrap());

    let (s, marked) = app.call(Method::PUT, &read, Some(&ola), None).await;
    assert_eq!(s, StatusCode::OK, "{marked}");
    assert!(marked["read_at"].is_string());
    let (_, again) = app.call(Method::PUT, &read, Some(&ola), None).await;
    assert_eq!(again["read_at"], marked["read_at"], "marking again keeps the first time");
    let (_, theirs) = app.get("/v1/links", &ola).await;
    assert!(theirs[0]["read_at"].is_string());

    let (_, all) = app.get("/v1/links", &teacher).await;
    assert_eq!(all[0]["read_by"], json!([{ "id": ola_id, "name": "Ola" }]));
    let (s, _) = app.call(Method::PUT, &read, Some(&teacher), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "teachers don't mark links read");
    let (s, _) = app.call(Method::PUT, &read, Some(&piotr), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "not shared with Piotr");

    let (s, unread) = app.call(Method::DELETE, &read, Some(&ola), None).await;
    assert_eq!((s, &unread["read_at"]), (StatusCode::OK, &Value::Null));
    let (_, all) = app.get("/v1/links", &teacher).await;
    assert_eq!(all[0]["read_by"], json!([]));
}

#[sqlx::test]
async fn names_not_emails(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (_, ola) = app.student(&teacher, "ola@example.com", json!({})).await;

    // Anyone sets their own name; a teacher too.
    let (s, me) = app.patch("/v1/me", &teacher, json!({ "name": "  Scott Smith " })).await;
    assert_eq!((s, me["name"].as_str()), (StatusCode::OK, Some("Scott Smith")));

    // Links name the teacher; a user without a name shows none, never their e-mail.
    let (_, link) = app
        .post(
            "/v1/links",
            &teacher,
            json!({ "url": "https://example.org/n", "title": "N", "audience": "all_students" }),
        )
        .await;
    assert_eq!(link["shared_by"]["name"], "Scott Smith");
    let (_, me) = app.patch("/v1/me", &teacher, json!({ "name": "" })).await;
    assert_eq!(me["name"], Value::Null);
    let (_, theirs) = app.get("/v1/links", &ola).await;
    assert_eq!(theirs[0]["shared_by"]["name"], Value::Null, "{theirs}");

    // Signing in with Google fills in a missing name, and doesn't replace one that is set.
    let sign_in = |token: String| app.call(Method::POST, "/v1/auth/google", None, Some(json!({ "id_token": token })));
    let (s, signed) = sign_in(id_token("ola@example.com", json!({ "name": "Ola Nowak" }))).await;
    assert_eq!((s, signed["me"]["name"].as_str()), (StatusCode::OK, Some("Ola Nowak")));
    app.patch("/v1/me", &ola, json!({ "name": "Ola" })).await;
    let (_, signed) = sign_in(id_token("ola@example.com", json!({ "name": "Aleksandra Nowak" }))).await;
    assert_eq!(signed["me"]["name"], "Ola");
}

#[sqlx::test]
async fn interface_language(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (_, ola) = app.student(&teacher, "ola@example.com", json!({ "name": "Ola" })).await;

    // English by default; a student switches to Polish, keeping their name.
    let (_, me) = app.get("/v1/me", &ola).await;
    assert_eq!(me["ui_language"], "en");
    let (s, me) = app.patch("/v1/me", &ola, json!({ "ui_language": "pl" })).await;
    assert_eq!((s, me["ui_language"].as_str(), me["name"].as_str()), (StatusCode::OK, Some("pl"), Some("Ola")));
    let (_, me) = app.get("/v1/me", &ola).await;
    assert_eq!(me["ui_language"], "pl");

    // Only the languages the web app has.
    let (s, err) = app.patch("/v1/me", &ola, json!({ "ui_language": "de" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{err}");
}

#[sqlx::test]
async fn key_words_and_vocabulary(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "level": "B2" })).await;
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;

    // A reading with key words: trimmed, repeats dropped; students see them before answering.
    let mut body = exercise_body(&[&ola_id]);
    body["shared"] = false.into();
    body["passage"] = "She was reluctant to leave.".into();
    body["key_words"] = json!([
        { "word": " reluctant ", "meaning": "not wanting to do something" },
        { "word": "Reluctant" },
        { "word": "leave", "meaning": "" }
    ]);
    let (s, exercise) = app.post("/v1/exercises", &teacher, body).await;
    assert_eq!(s, StatusCode::CREATED, "{exercise}");
    let id = exercise["id"].as_str().unwrap();
    let (_, seen) = app.get(&format!("/v1/exercises/{id}"), &ola).await;
    assert_eq!(
        seen["key_words"],
        json!([{ "word": "reluctant", "meaning": "not wanting to do something" }, { "word": "leave", "meaning": null }])
    );
    let (_, changed) = app.patch(&format!("/v1/exercises/{id}"), &teacher, json!({ "key_words": [] })).await;
    assert_eq!(changed["key_words"], json!([]));

    // Ola adds words from the reading, and one of her own; a repeat is a conflict.
    let add = |word: &str, extra: Value| {
        let mut body = extra;
        body["word"] = word.into();
        app.post("/v1/students/me/vocabulary", &ola, body)
    };
    let (s, word) = add("reluctant", json!({ "meaning": "not wanting", "exercise_id": id })).await;
    assert_eq!(s, StatusCode::CREATED, "{word}");
    assert_eq!((word["stage"].as_i64(), word["exercise_title"].as_str()), (Some(0), Some("Mixed conditionals")));
    let (s, _) = add("Reluctant", json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = add("thrive", json!({})).await;
    assert_eq!(s, StatusCode::CREATED);
    // Not to someone else's list, nor from an exercise she can't see.
    let (s, _) = app.post(&format!("/v1/students/{ola_id}/vocabulary"), &piotr, json!({ "word": "x" })).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = app.post("/v1/students/me/vocabulary", &piotr, json!({ "word": "x", "exercise_id": id })).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Both are due today. Remembering moves a word on; forgetting brings it back tomorrow.
    let (_, due) = app.get("/v1/students/me/vocabulary?due=true", &ola).await;
    assert_eq!(due["items"].as_array().unwrap().len(), 2);
    let word_id = word["id"].as_str().unwrap();
    let (s, reviewed) =
        app.post(&format!("/v1/vocabulary/{word_id}/reviews"), &ola, json!({ "remembered": true })).await;
    assert_eq!((s, reviewed["stage"].as_i64(), reviewed["reviews"].as_i64()), (StatusCode::OK, Some(1), Some(1)));
    let (_, due) = app.get("/v1/students/me/vocabulary?due=true", &ola).await;
    assert_eq!(due["items"][0]["word"], "thrive");
    let thrive = due["items"][0]["id"].as_str().unwrap().to_owned();
    let (_, forgot) = app.post(&format!("/v1/vocabulary/{thrive}/reviews"), &ola, json!({ "remembered": false })).await;
    assert_eq!((forgot["stage"].as_i64(), forgot["lapses"].as_i64()), (Some(0), Some(1)));

    // The teacher (and agents) see the list in the context, least known first; others get 404 for her words.
    let (_, context) = app.get(&format!("/v1/students/{ola_id}/context"), &teacher).await;
    let words: Vec<_> = context["vocabulary"].as_array().unwrap().iter().map(|w| w["word"].clone()).collect();
    assert_eq!(words, [json!("thrive"), json!("reluctant")]);
    let (s, _) = app.delete(&format!("/v1/vocabulary/{word_id}"), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, edited) =
        app.patch(&format!("/v1/vocabulary/{word_id}"), &ola, json!({ "example": "I was reluctant." })).await;
    assert_eq!((s, edited["example"].as_str()), (StatusCode::OK, Some("I was reluctant.")));
    let (s, _) = app.delete(&format!("/v1/vocabulary/{word_id}"), &ola).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, all) = app.get("/v1/students/me/vocabulary", &ola).await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
}

#[sqlx::test]
async fn vocabulary_exercises(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (s, _) = app.post("/v1/categories", &teacher, json!({ "name": "Vocabulary" })).await;
    assert_eq!(s, StatusCode::CREATED);
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "level": "B2" })).await;
    let (s, empty) = app.post("/v1/students/me/vocabulary/exercises", &ola, json!({})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{empty}");

    let words = [
        json!({ "word": "solemn", "meaning": "serious", "example": "Parts of the day are Solemn." }),
        json!({ "word": "reluctant", "meaning": "not wanting to do something" }),
        json!({ "word": "thrive" }),
    ];
    let mut ids = Vec::new();
    for w in words {
        let (s, added) = app.post("/v1/students/me/vocabulary", &ola, w).await;
        assert_eq!(s, StatusCode::CREATED);
        ids.push(added["id"].as_str().unwrap().to_owned());
    }
    // "thrive" has been practised already, so two words leave it out.
    app.post(&format!("/v1/vocabulary/{}/reviews", ids[2]), &ola, json!({ "remembered": true })).await;
    let (s, _) = app.post("/v1/students/me/vocabulary/exercises", &ola, json!({ "count": 31 })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, exercise) = app.post("/v1/students/me/vocabulary/exercises", &ola, json!({ "count": 2 })).await;
    assert_eq!(s, StatusCode::CREATED, "{exercise}");
    assert_eq!((exercise["level"].as_str(), exercise["category"]["slug"].as_str()), (Some("B2"), Some("vocabulary")));
    let items = exercise["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let item = |word: &str| items.iter().find(|i| i["id"] == format!("v-{word}")).unwrap();
    let gap = item(&ids[0]);
    assert_eq!(
        (gap["type"].as_str(), gap["prompt"].as_str()),
        (Some("gap_fill"), Some("Complete the sentence: Parts of the day are ___."))
    );
    assert_eq!(gap["answers"], json!(["Solemn"]), "graded ignoring case");
    // The gap's word is in the bank, with the others that fit no gap.
    let mut bank: Vec<String> = serde_json::from_value(exercise["word_bank"].clone()).unwrap();
    bank.sort();
    assert_eq!(bank, ["Solemn", "reluctant", "thrive"]);
    let choice = item(&ids[1]);
    assert_eq!(choice["type"], "multiple_choice");
    assert_eq!(choice["options"].as_array().unwrap().len(), 3, "the word and her other two words");

    // Answering counts as practice: right moves "solemn" on, a wrong choice sends "reluctant" back.
    let id = exercise["id"].as_str().unwrap();
    let correct = choice["correct_option_id"].as_str().unwrap();
    let wrong = if correct == "a" { "b" } else { "a" };
    let answers = json!({ "answers": [
        { "item_id": gap["id"], "answer": "solemn" },
        { "item_id": choice["id"], "answer": wrong }
    ] });
    let (s, attempt) = app.post(&format!("/v1/exercises/{id}/attempts"), &ola, answers).await;
    assert_eq!(s, StatusCode::CREATED, "{attempt}");
    let (_, list) = app.get("/v1/students/me/vocabulary", &ola).await;
    let stage = |id: &str| {
        let w = list["items"].as_array().unwrap().iter().find(|w| w["id"] == id).unwrap();
        (w["stage"].as_i64().unwrap(), w["reviews"].as_i64().unwrap(), w["lapses"].as_i64().unwrap())
    };
    assert_eq!(stage(&ids[0]), (1, 1, 0));
    assert_eq!(stage(&ids[1]), (0, 1, 1));

    // The teacher can make one for her too; others can't.
    let (s, made) =
        app.post(&format!("/v1/students/{ola_id}/vocabulary/exercises"), &teacher, json!({ "count": 1 })).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    assert_eq!(made["items"].as_array().unwrap().len(), 1);
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;
    let (s, _) = app.post(&format!("/v1/students/{ola_id}/vocabulary/exercises"), &piotr, json!({})).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[sqlx::test]
async fn welcome_emails_off(db: PgPool) {
    let mut app = TestApp::new(db);
    app.state.welcome_emails = false;
    app.router = ecm::app(app.state.clone());
    let teacher = app.teacher().await;
    let (s, student) = app.post("/v1/students", &teacher, json!({ "email": "new@example.com" })).await;
    assert_eq!(s, StatusCode::CREATED, "{student}");
    assert!(app.mails.lock().unwrap().is_empty(), "no welcome e-mail");
    let (_, keys) = app.get(&format!("/v1/students/{}/keys", student["id"].as_str().unwrap()), &teacher).await;
    assert_eq!(keys, json!([]), "and no key made for one");
    let (_, info) = app.call(Method::GET, "/v1/info", None, None).await;
    assert_eq!(info["welcome_emails"], false);
}

#[sqlx::test]
async fn students_rewrite_answers_until_accepted(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({})).await;
    let (_, exercise) = app.post("/v1/exercises", &teacher, exercise_body(&[&ola_id])).await;
    let id = exercise["id"].as_str().unwrap();
    let answers = json!({ "answers": [
        { "item_id": "q1", "answer": "a" },
        { "item_id": "q2", "answer": "hadn't missed" },
        { "item_id": "free", "answer": "If I would have studied, I am a doctor." }
    ] });
    let (_, attempt) = app.post(&format!("/v1/exercises/{id}/attempts"), &ola, answers).await;
    let attempt_id = attempt["id"].as_str().unwrap();
    let path = format!("/v1/attempts/{attempt_id}");
    let retries = format!("{path}/retries");
    let retry = |answer: &str| app.post(&retries, &ola, json!({ "item_id": "free", "answer": answer }));
    let answer = |a: &Value, item: &str| {
        a["answers"].as_array().unwrap().iter().find(|x| x["item_id"] == item).cloned().unwrap()
    };

    // Nothing to rewrite until the teacher marks it wrong; automatic grades can't be rewritten.
    assert!(!answer(&attempt, "free")["can_retry"].as_bool().unwrap());
    let (s, _) = retry("If I had studied, I would be a doctor.").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) = app.post(&retries, &ola, json!({ "item_id": "q1", "answer": "b" })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let wrong = json!({ "answers": [{ "item_id": "free", "correct": false, "feedback": "No 'would' after if." }] });
    let (_, reviewed) = app.patch(&path, &teacher, wrong.clone()).await;
    assert!(answer(&reviewed, "free")["can_retry"].as_bool().unwrap());
    let (s, _) = app.post(&retries, &teacher, json!({ "item_id": "free", "answer": "x" })).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only the student rewrites");

    // The rewrite waits for the teacher again, with the earlier answer and its feedback kept.
    let (s, rewritten) = retry("If I had studied, I would be a doctor now.").await;
    assert_eq!(s, StatusCode::OK, "{rewritten}");
    let free = answer(&rewritten, "free");
    assert_eq!((free["correct"].clone(), free["feedback"].clone()), (Value::Null, Value::Null));
    assert_eq!(free["earlier_tries"][0]["given"], "If I would have studied, I am a doctor.");
    assert_eq!(free["earlier_tries"][0]["feedback"], "No 'would' after if.");
    assert_eq!(rewritten["score"]["pending"], 1);
    let (_, queue) = app.get("/v1/attempts?pending=true", &teacher).await;
    assert_eq!(queue["items"][0]["id"], attempt_id, "back in the review queue");
    let (s, _) = retry("again").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "not while it waits");

    // Wrong again, rewritten again, then accepted: no more rewrites.
    app.patch(&path, &teacher, wrong).await;
    let (_, second) = retry("Had I studied, I would be a doctor now.").await;
    assert_eq!(answer(&second, "free")["earlier_tries"].as_array().unwrap().len(), 2);
    let (_, accepted) =
        app.patch(&path, &teacher, json!({ "answers": [{ "item_id": "free", "correct": true }] })).await;
    let free = answer(&accepted, "free");
    assert_eq!((free["correct"].as_bool(), free["can_retry"].as_bool()), (Some(true), Some(false)));
    let (_, assignments) = app.get("/v1/assignments?student=me", &ola).await;
    assert_eq!(assignments["items"][0]["status"], "completed");
}

#[sqlx::test]
async fn library(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    app.categories(&teacher).await;
    let (ola_id, ola) = app.student(&teacher, "ola@example.com", json!({ "level": "C1" })).await;
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;

    // A teacher's exercise is in the library by default; a student's own one is private.
    let mut body = exercise_body(&[&ola_id]);
    body["rationale"] = "Ola keeps putting would in the if-clause".into();
    let (_, shared) = app.post("/v1/exercises", &teacher, body).await;
    assert_eq!(shared["shared"], true);
    let shared_id = shared["id"].as_str().unwrap();
    let mut own = exercise_body(&[]);
    own["slug"] = Value::Null;
    own["shared"] = true.into();
    let (s, own) = app.post("/v1/exercises", &ola, own).await;
    assert_eq!(s, StatusCode::CREATED, "{own}");
    assert_eq!(own["shared"], false, "students' exercises stay private");
    let own_id = own["id"].as_str().unwrap();
    let (s, _) = app.patch(&format!("/v1/exercises/{own_id}"), &ola, json!({ "shared": true })).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // Piotr, a new student, finds it in the library, without the answers or the teacher's reason for it.
    let (_, list) = app.get("/v1/exercises", &piotr).await;
    let ids: Vec<&str> = list["items"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [shared_id]);
    assert_eq!(
        (list["items"][0]["mine"].as_bool(), list["items"][0]["answers_hidden"].as_bool()),
        (Some(false), Some(true))
    );
    assert!(list["items"][0]["rationale"].is_null());
    let (_, mine) = app.get("/v1/exercises?mine=true", &piotr).await;
    assert_eq!(mine["items"], json!([]));
    let (s, _) = app.get(&format!("/v1/exercises/{own_id}"), &piotr).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, ola_mine) = app.get("/v1/exercises?mine=true", &ola).await;
    assert_eq!(ola_mine["items"].as_array().unwrap().len(), 2);

    // Doing it assigns it to him, so it shows with his work and his teacher sees it.
    let (s, attempt) = app
        .post(
            &format!("/v1/exercises/{shared_id}/attempts"),
            &piotr,
            json!({ "answers": [{ "item_id": "q1", "answer": "b" }] }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{attempt}");
    let (_, assignments) = app.get("/v1/assignments?student=me", &piotr).await;
    assert_eq!(assignments["items"][0]["exercise"]["id"], shared_id);
    assert_eq!(assignments["items"][0]["assigned_by"]["id"], assignments["items"][0]["student"]["id"]);
    let (_, seen) = app.get(&format!("/v1/exercises/{shared_id}"), &piotr).await;
    assert_eq!((seen["mine"].as_bool(), seen["answers_hidden"].as_bool()), (Some(true), Some(false)));

    // The teacher can take it out of the library; Piotr keeps it, since he did it.
    let (_, changed) = app.patch(&format!("/v1/exercises/{shared_id}"), &teacher, json!({ "shared": false })).await;
    assert_eq!(changed["shared"], false);
    let (s, _) = app.get(&format!("/v1/exercises/{shared_id}"), &piotr).await;
    assert_eq!(s, StatusCode::OK);
}

#[sqlx::test]
async fn flashcards_and_trainings(db: PgPool) {
    let app = TestApp::new(db);
    let teacher = app.teacher().await;
    let (_, ola) = app.student(&teacher, "ola@example.com", json!({})).await;
    let (_, piotr) = app.student(&teacher, "piotr@example.com", json!({})).await;
    let card = |topic: &str, level: Value, front: &str, back: &str| json!({ "topic": topic, "level": level, "front": front, "back": back });

    // The migrations bring 200 cards per level; the rest of the test uses its own.
    let (_, topics) = app.get("/v1/flashcards/topics", &ola).await;
    let topics = topics.as_array().unwrap();
    assert_eq!(topics.len(), 60, "10 topics at 6 levels");
    assert!(topics.iter().all(|t| t["cards"] == 20));
    sqlx::query("DELETE FROM flashcards").execute(&app.state.db).await.unwrap();

    // Teachers add cards; an invalid one stops them all, and a repeat updates.
    let cards = json!({ "cards": [
        card("Travel", json!("A2"), "ticket", "bilet"),
        card("Travel", json!("B1"), "boarding pass", "karta pokładowa"),
        card("travel", json!("B1"), "delay", "opóźnienie"),
        card("Work", Value::Null, "deadline", "termin"),
    ] });
    let (s, _) = app.post("/v1/flashcards", &ola, cards.clone()).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let bad =
        json!({ "cards": [card("Travel", json!("A2"), "ticket", "bilet"), card("Travel", json!("A2"), "x", " ")] });
    let (s, e) = app.post("/v1/flashcards", &teacher, bad).await;
    assert_eq!((s, e["message"].as_str()), (StatusCode::BAD_REQUEST, Some("card 2: back is required")));
    let (s, added) = app.post("/v1/flashcards", &teacher, cards).await;
    assert_eq!((s, added), (StatusCode::OK, json!({ "created": 4, "updated": 0 })));
    let again = json!({ "cards": [card("TRAVEL", json!("A2"), "Ticket", "bilet; mandat")] });
    let (_, added) = app.post("/v1/flashcards", &teacher, again).await;
    assert_eq!(added, json!({ "created": 0, "updated": 1 }));

    // Everyone sees them, with their own progress only.
    let (_, page) = app.get("/v1/flashcards?topic=travel&q=mandat", &ola).await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!((page["items"][0]["topic"].as_str(), &page["items"][0]["stage"]), (Some("Travel"), &Value::Null));
    let ticket = page["items"][0]["id"].as_str().unwrap().to_owned();
    let review = format!("/v1/flashcards/{ticket}/reviews");
    let (s, r) = app.post(&review, &ola, json!({ "remembered": false })).await;
    assert_eq!((s, &r["stage"], &r["reviews"], &r["lapses"]), (StatusCode::OK, &json!(0), &json!(1), &json!(1)));
    let (_, r) = app.post(&review, &ola, json!({ "remembered": true })).await;
    assert_eq!((&r["stage"], &r["reviews"], &r["lapses"]), (&json!(1), &json!(2), &json!(1)));

    let (_, topics) = app.get("/v1/flashcards/topics", &ola).await;
    let row = |topic: &str, level: Value, n: [i64; 4]| json!({ "topic": topic, "level": level, "cards": n[0], "new": n[1], "due": n[2], "hard": n[3] });
    assert_eq!(topics.as_array().unwrap().len(), 3);
    assert_eq!(topics[0], row("Travel", json!("A2"), [1, 0, 0, 1]));
    assert_eq!((&topics[1]["topic"], &topics[1]["cards"]), (&json!("Travel"), &json!(2)));
    assert_eq!(topics[2], row("Work", Value::Null, [1, 1, 0, 0]));
    let (_, topics) = app.get("/v1/flashcards/topics", &piotr).await;
    assert_eq!(topics[0], row("Travel", json!("A2"), [1, 1, 0, 0]), "Ola's practice is hers");

    // Drawing by topic, level and progress.
    let draw = async |key: &str, settings: Value| {
        let (s, d) = app.post("/v1/flashcards/draw", key, settings).await;
        assert_eq!(s, StatusCode::OK, "{d}");
        let mut fronts: Vec<String> =
            d["cards"].as_array().unwrap().iter().map(|c| c["front"].as_str().unwrap().to_owned()).collect();
        fronts.sort();
        (fronts, d["others"].as_array().unwrap().len())
    };
    assert_eq!(draw(&ola, json!({})).await.0.len(), 4);
    assert_eq!(draw(&ola, json!({ "topics": ["TRAVEL"], "levels": ["B1"] })).await.0, ["boarding pass", "delay"]);
    assert_eq!(draw(&ola, json!({ "topics": ["Travel"], "cards": "new" })).await.0, ["boarding pass", "delay"]);
    assert_eq!(draw(&ola, json!({ "cards": "hard" })).await.0, ["Ticket"]);
    assert_eq!(draw(&ola, json!({ "cards": "due" })).await.0, [] as [&str; 0]);
    sqlx::query("UPDATE flashcard_progress SET due_on = current_date").execute(&app.state.db).await.unwrap();
    assert_eq!(draw(&ola, json!({ "cards": "due", "mode": "choose" })).await, (vec!["Ticket".to_owned()], 3));
    assert_eq!(draw(&piotr, json!({ "cards": "due" })).await.0, [] as [&str; 0]);
    let (s, _) = app.post("/v1/flashcards/draw", &ola, json!({ "count": 101 })).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Saved trainings are private; the same name replaces.
    let save = |count: i64| json!({ "name": "Podróże", "settings": { "topics": ["Travel"], "count": count, "direction": "back", "mode": "type" } });
    let (s, saved) = app.post("/v1/flashcards/trainings", &ola, save(5)).await;
    assert_eq!(s, StatusCode::OK, "{saved}");
    app.post("/v1/flashcards/trainings", &ola, save(7)).await;
    let (_, mine) = app.get("/v1/flashcards/trainings", &ola).await;
    assert_eq!(mine.as_array().unwrap().len(), 1);
    assert_eq!(
        mine[0]["settings"],
        json!({ "topics": ["Travel"], "levels": [], "cards": "all", "count": 7, "direction": "back", "mode": "type" })
    );
    let path = format!("/v1/flashcards/trainings/{}", saved["id"].as_str().unwrap());
    assert_eq!(app.get("/v1/flashcards/trainings", &piotr).await.1, json!([]));
    assert_eq!(app.delete(&path, &piotr).await.0, StatusCode::NOT_FOUND);
    assert_eq!(app.delete(&path, &ola).await.0, StatusCode::NO_CONTENT);

    // Teachers fix and delete cards; progress stays with a fixed card.
    let path = format!("/v1/flashcards/{ticket}");
    assert_eq!(app.patch(&path, &ola, json!({ "back": "x" })).await.0, StatusCode::FORBIDDEN);
    assert_eq!(app.patch(&path, &teacher, json!({ "front": "Delay" })).await.0, StatusCode::CONFLICT);
    let (s, fixed) = app.patch(&path, &teacher, json!({ "front": "ticket", "level": null })).await;
    assert_eq!((s, &fixed["front"], &fixed["level"]), (StatusCode::OK, &json!("ticket"), &Value::Null));
    let (_, page) = app.get("/v1/flashcards?q=ticket", &ola).await;
    assert_eq!(page["items"][0]["reviews"], 2);
    assert_eq!(app.delete(&path, &ola).await.0, StatusCode::FORBIDDEN);
    assert_eq!(app.delete(&path, &teacher).await.0, StatusCode::NO_CONTENT);
    assert_eq!(app.post(&review, &ola, json!({ "remembered": true })).await.0, StatusCode::NOT_FOUND);
}
