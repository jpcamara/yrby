use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use laravel::broadcast;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use laravel_yrby::{Yrby, YrbyServiceProvider};
use serde_json::{Value, json};
use yrs::sync::{Message, SyncMessage};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, GetString, StateVector, Text, Transact, Update};

const SECRET: &str = "test-secret-at-least-32-bytes-long!!";

/// SQLite, or the Postgres server in `YRBY_TEST_POSTGRES_URL`.
fn database() -> [(&'static str, &'static str); 2] {
    match std::env::var("YRBY_TEST_POSTGRES_URL") {
        Ok(url) => [("DB_CONNECTION", "postgres"), ("DATABASE_URL", url.leak())],
        Err(_) => [
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite://storage/test.sqlite?mode=rwc"),
        ],
    }
}

fn configure() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("YRBY_SECRET", SECRET),
            ("QUEUE_CONNECTION", "sync"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .with_envs(database())
        .with_providers(|providers| {
            providers.add(YrbyServiceProvider);
        })
        .refresh_database()
}

fn create() -> Application {
    configure().create()
}

/// Compacts every 4 clean changes.
fn create_compacting() -> Application {
    configure()
        .with_envs([("YRBY_COMPACT_EVERY", "4")])
        .create()
}

/// Successive edits by one client, each as its own yrby frame.
fn edits(parts: &[&str]) -> Vec<String> {
    let doc = Doc::new();
    let body = doc.get_or_insert_text("body");
    parts
        .iter()
        .map(|part| {
            let mut txn = doc.transact_mut();
            let len = body.len(&txn);
            body.insert(&mut txn, len, part);
            frame(Message::Sync(SyncMessage::Update(txn.encode_update_v1())))
        })
        .collect()
}

async fn send(app: &Application, update: &str, id: i64) {
    app.post("/api/yrby/message")
        .header("content-type", "application/json")
        .body(json!({ "grant": grant("posts/1/body"), "name": "body", "data": { "update": update, "id": id } }).to_string())
        .await
        .assert_ok();
}

/// The document's text, as a joining client loads it: every reply to its
/// SyncStep1 applied, the last being the SyncStep2.
async fn loaded(app: &Application) -> String {
    let step1 = frame(Message::Sync(
        SyncMessage::SyncStep1(StateVector::default()),
    ));
    let replies: Value = app
        .post("/api/yrby/message")
        .header("content-type", "application/json")
        .body(
            json!({ "grant": grant("posts/1/body"), "name": "body", "data": { "update": step1 } })
                .to_string(),
        )
        .await
        .json();
    let replies = replies.as_array().expect("replies");
    let doc = Doc::new();
    let body = doc.get_or_insert_text("body");
    for (index, reply) in replies.iter().enumerate() {
        let bytes = STANDARD.decode(reply["update"].as_str().unwrap()).unwrap();
        let (Message::Sync(SyncMessage::SyncStep2(update))
        | Message::Sync(SyncMessage::Update(update))) = Message::decode_v1(&bytes).unwrap()
        else {
            panic!("expected a sync reply, got {reply}");
        };
        if index == replies.len() - 1 {
            assert!(
                matches!(
                    Message::decode_v1(&bytes).unwrap(),
                    Message::Sync(SyncMessage::SyncStep2(_))
                ),
                "the SyncStep2 comes last"
            );
        }
        doc.transact_mut()
            .apply_update(Update::decode_v1(&update).unwrap())
            .unwrap();
    }
    body.get_string(&doc.transact())
}

async fn tail_rows() -> i64 {
    laravel::db::query!("SELECT COUNT(*) FROM y_document_updates")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap_or(0)
}

fn grant(key: &str) -> String {
    Yrby::new(SECRET).grant(key, "body", 300)
}

fn frame(message: Message) -> String {
    STANDARD.encode(message.encode_v1())
}

/// A client doc with `text` typed into it, and the change as a yrby frame.
fn typed(text: &str) -> (Doc, String) {
    let doc = Doc::new();
    let body = doc.get_or_insert_text("body");
    let update = {
        let mut txn = doc.transact_mut();
        body.insert(&mut txn, 0, text);
        txn.encode_update_v1()
    };
    (doc, frame(Message::Sync(SyncMessage::Update(update))))
}

#[laravel::test(app = create)]
async fn open_answers_the_channel_and_a_handshake(app: Application) {
    let response = app
        .post("/api/yrby/open")
        .header("content-type", "application/json")
        .body(json!({ "grant": grant("posts/1/body"), "name": "body" }).to_string())
        .await;
    response.assert_ok();
    let body: Value = response.json();
    assert_eq!(body["channel"], Yrby::new(SECRET).channel("posts/1/body"));
    assert!(body["channel"].as_str().unwrap().starts_with("yrby."));
    assert!(body["handshake"]["update"].is_string());
}

#[laravel::test(app = create)]
async fn open_refuses_a_bad_grant(app: Application) {
    app.post("/api/yrby/open")
        .header("content-type", "application/json")
        .body(json!({ "grant": "forged", "name": "body" }).to_string())
        .await
        .assert_status(403);
    // A grant for another attribute doesn't open this one.
    app.post("/api/yrby/open")
        .header("content-type", "application/json")
        .body(json!({ "grant": grant("posts/1/body"), "name": "title" }).to_string())
        .await
        .assert_status(403);
}

#[laravel::test(app = create)]
async fn a_change_is_stored_relayed_to_others_and_acked(app: Application) {
    let broadcasts = broadcast::fake();
    let (_, update) = typed("hello");

    let response = app
        .post("/api/yrby/message")
        .header("content-type", "application/json")
        .header("x-socket-id", "123.456")
        .body(
            json!({
                "grant": grant("posts/1/body"),
                "name": "body",
                "data": { "update": update, "id": 7 },
            })
            .to_string(),
        )
        .await;
    response.assert_ok();
    assert_eq!(response.json(), json!([{ "ack": 7 }]));

    let sent = broadcasts.broadcast_named(laravel_yrby::UPDATE_EVENT);
    assert_eq!(sent.len(), 1);
    let channel = format!("private-{}", Yrby::new(SECRET).channel("posts/1/body"));
    assert_eq!(sent[0].channels, [channel]);
    assert_eq!(sent[0].socket.as_deref(), Some("123.456"));
    assert_eq!(sent[0].payload["update"], update);

    // A client joining later gets the change from the store.
    let step1 = frame(Message::Sync(
        SyncMessage::SyncStep1(StateVector::default()),
    ));
    let replies: Value = app
        .post("/api/yrby/message")
        .header("content-type", "application/json")
        .body(
            json!({
                "grant": grant("posts/1/body"),
                "name": "body",
                "data": { "update": step1 },
            })
            .to_string(),
        )
        .await
        .json();
    let encoded = replies[0]["update"].as_str().expect("a sync reply");
    let Message::Sync(SyncMessage::SyncStep2(state)) =
        Message::decode_v1(&STANDARD.decode(encoded).unwrap()).unwrap()
    else {
        panic!("expected SyncStep2, got {replies}");
    };
    let joined = Doc::new();
    let body = joined.get_or_insert_text("body");
    joined
        .transact_mut()
        .apply_update(Update::decode_v1(&state).unwrap())
        .unwrap();
    assert_eq!(body.get_string(&joined.transact()), "hello");
}

#[laravel::test(app = create)]
async fn a_message_with_a_bad_grant_is_refused_and_not_relayed(app: Application) {
    let broadcasts = broadcast::fake();
    let (_, update) = typed("nope");
    app.post("/api/yrby/message")
        .header("content-type", "application/json")
        .body(
            json!({ "grant": "forged", "name": "body", "data": { "update": update, "id": 1 } })
                .to_string(),
        )
        .await
        .assert_status(403);
    broadcasts.assert_nothing_broadcasted();
}

#[laravel::test(app = create)]
async fn documents_are_kept_apart(app: Application) {
    let (_, update) = typed("one");
    app.post("/api/yrby/message")
        .header("content-type", "application/json")
        .body(json!({ "grant": grant("posts/1/body"), "name": "body", "data": { "update": update, "id": 1 } }).to_string())
        .await
        .assert_ok();
    let sv_two = app
        .post("/api/yrby/open")
        .header("content-type", "application/json")
        .body(json!({ "grant": grant("posts/2/body"), "name": "body" }).to_string())
        .await
        .json();
    let encoded = sv_two["handshake"]["update"].as_str().unwrap();
    let Message::Sync(SyncMessage::SyncStep1(sv)) =
        Message::decode_v1(&STANDARD.decode(encoded).unwrap()).unwrap()
    else {
        panic!("expected SyncStep1");
    };
    assert_eq!(sv, StateVector::default(), "posts/2 is still empty");
}

#[laravel::test(app = create)]
async fn a_large_change_goes_out_in_parts_under_reverbs_limit(app: Application) {
    let broadcasts = broadcast::fake();
    let (_, update) = typed(&"x".repeat(20_000));

    app.post("/api/yrby/message")
        .header("content-type", "application/json")
        .header("x-socket-id", "123.456")
        .body(json!({ "grant": grant("posts/1/body"), "name": "body", "data": { "update": update, "id": 3 } }).to_string())
        .await
        .assert_ok();

    assert!(
        broadcasts
            .broadcast_named(laravel_yrby::UPDATE_EVENT)
            .is_empty()
    );
    let parts = broadcasts.broadcast_named(laravel_yrby::UPDATE_PART_EVENT);
    assert!(parts.len() > 1, "split into {} parts", parts.len());
    for (index, part) in parts.iter().enumerate() {
        assert_eq!(part.socket.as_deref(), Some("123.456"));
        assert_eq!(part.payload["index"], index);
        assert_eq!(part.payload["count"], parts.len());
        assert!(part.payload.to_string().len() < 10_000);
    }
    let joined: String = parts
        .iter()
        .map(|part| part.payload["data"].as_str().unwrap())
        .collect();
    assert_eq!(joined, update);
}

#[laravel::test(app = create_compacting)]
async fn changes_fold_into_the_snapshot(app: Application) {
    let updates = edits(&["a", "b", "c", "d", "e"]);
    for (id, update) in updates.iter().enumerate() {
        send(&app, update, id as i64).await;
    }
    // The fourth change compacted all four; the fifth is the tail.
    assert_eq!(tail_rows().await, 1);
    let snapshot = laravel::db::query!("SELECT COUNT(*) FROM y_documents WHERE state IS NOT NULL")
        .scalar::<i64>()
        .await
        .unwrap();
    assert_eq!(snapshot, Some(1));
    assert_eq!(loaded(&app).await, "abcde");
}

#[laravel::test(app = create_compacting)]
async fn a_change_missing_its_dependency_is_kept_and_heals(app: Application) {
    let updates = edits(&["a", "b", "c", "d", "e", "f"]);
    // "a" never arrives until the end: everything after it is a causal gap.
    for (id, update) in updates.iter().enumerate().skip(1) {
        send(&app, update, id as i64).await;
    }
    // Compaction merged the gapped rows into the snapshot anyway.
    assert_eq!(tail_rows().await, 1);
    assert_eq!(loaded(&app).await, "");

    send(&app, &updates[0], 0).await;
    assert_eq!(loaded(&app).await, "abcdef");
}
