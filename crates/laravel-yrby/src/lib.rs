//! yrby's collaborative documents for [Laravel Rust](https://laravel.com/rust).
//!
//! Reverb speaks the Pusher protocol, where the server never sees what a client
//! sends over its socket. So a client sends its changes over HTTP, and the
//! server relays them to everyone else through Reverb:
//!
//! - `POST /api/yrby/open` with `{grant, name}` checks the grant and answers
//!   `{channel, handshake}`: the private channel to listen on, and the
//!   server's SyncStep1.
//! - `POST /api/yrby/message` with `{grant, name, data}` handles one yrby
//!   message (`data` is `{update, id}`). It stores a change, broadcasts it to
//!   the channel as an `update` event, leaving out the socket named in
//!   `X-Socket-ID`, and answers the messages for the sender: a sync reply or
//!   `{ack: id}`.
//!
//! Every request carries the grant, so the routes keep no session and any
//! process can serve any document.
//!
//! Register [`YrbyServiceProvider`] in `src/app.rs`, and authorize the channel
//! in `src/routes/channels.rs` with [`authorize_channel`]:
//!
//! ```ignore
//! channel.private("yrby.{token}", laravel_yrby::authorize_channel);
//! ```

mod store;

use std::sync::Arc;

use async_trait::async_trait;
use hmac::{Hmac, Mac};
use laravel::broadcast;
use laravel::config::{Config, Env, Section};
use laravel::container::{Inject, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Sha256;
use yrby_core::engine::{DocumentEngine, EngineError, Identity, Relay};
use yrby_core::grant::GrantSigner;

pub use store::DatabaseStore;

/// The broadcast event a relayed change arrives as.
pub const UPDATE_EVENT: &str = "update";

#[derive(Debug, Clone, Section)]
pub struct YrbyConfig {
    /// Signs and checks document grants, and derives channel names.
    #[env("YRBY_SECRET", default = "")]
    pub secret: String,
    /// How many clean changes a document collects before they are folded
    /// into its snapshot.
    #[env("YRBY_COMPACT_EVERY", default = 64)]
    pub compact_every: i64,
}

/// Adds yrby's routes, its migration, and the services they use.
pub struct YrbyServiceProvider;

impl ServiceProvider for YrbyServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(async |app| {
            let config = app.config().section::<YrbyConfig>();
            Ok(Yrby::new(&config.secret)
                .store(DatabaseStore::default().compact_every(config.compact_every)))
        });
        app.routing().api(|route| {
            route.post("/yrby/open", open);
            route.post("/yrby/message", message);
        });
        app.migrations()
            .add(laravel::db::migrations!("database/migrations"));
    }

    async fn boot(&self, app: &laravel::container::Container) -> laravel::Result<()> {
        if app.config().section::<YrbyConfig>().secret.is_empty() {
            return Err(laravel::Error::msg("laravel-yrby: set YRBY_SECRET"));
        }
        Ok(())
    }
}

/// The grant signer and channel naming, from `YRBY_SECRET`.
#[derive(Clone)]
pub struct Yrby {
    signer: GrantSigner,
    secret: Arc<Vec<u8>>,
    store: Arc<DatabaseStore>,
}

impl Yrby {
    pub fn new(secret: &str) -> Self {
        Self {
            signer: GrantSigner::new(secret),
            secret: Arc::new(secret.as_bytes().to_vec()),
            store: Arc::new(DatabaseStore::default()),
        }
    }

    pub fn store(mut self, store: DatabaseStore) -> Self {
        self.store = Arc::new(store);
        self
    }

    /// A grant that opens document `key` as attribute `name` for
    /// `ttl_seconds`. Hand it to the page that edits the document.
    pub fn grant(&self, key: &str, name: &str, ttl_seconds: i64) -> String {
        self.signer.sign(key, name, ttl_seconds)
    }

    /// The private channel a document's changes go out on, without Pusher's
    /// `private-` prefix. It is derived from the key with the secret, so only
    /// a client the server opened the document for learns it.
    pub fn channel(&self, key: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("any key length");
        mac.update(b"yrby-channel:");
        mac.update(key.as_bytes());
        format!("yrby.{}", hex::encode(&mac.finalize().into_bytes()[..16]))
    }

    fn engine(&self, socket: Option<String>) -> DocumentEngine {
        DocumentEngine::new(
            self.store.clone(),
            Arc::new(ReverbRelay {
                yrby: self.clone(),
                socket,
            }),
            Arc::new(self.signer.clone()),
        )
    }
}

/// Authorizes a subscription to a document's channel. Knowing the channel
/// name is the capability: only [`open`] hands it out, after checking a grant.
pub async fn authorize_channel() -> bool {
    true
}

/// Sends a change to every subscriber except the socket that made it.
struct ReverbRelay {
    yrby: Yrby,
    socket: Option<String>,
}

impl ReverbRelay {
    async fn send(&self, channel: &str, event: &str, payload: Value) -> Result<(), EngineError> {
        let send = broadcast::private(channel.to_string()).send_now(event.to_string(), payload);
        let send = match &self.socket {
            Some(socket) => send.except_socket(socket.clone()),
            None => send,
        };
        send.await.map_err(|error| error.to_string())?;
        Ok(())
    }
}

#[async_trait]
impl Relay for ReverbRelay {
    async fn relay(&self, key: &str, message: String) -> Result<(), EngineError> {
        let channel = self.yrby.channel(key);
        let payload: Value = serde_json::from_str(&message)?;
        let Some(encoded) = payload
            .get("update")
            .and_then(Value::as_str)
            .filter(|encoded| encoded.len() > MAX_PART_CHARS)
        else {
            return self.send(&channel, UPDATE_EVENT, payload).await;
        };
        // Reverb refuses a publish over REVERB_MAX_REQUEST_SIZE (10 KB by
        // default), so a large change goes out in parts, in order, and the
        // client puts them back together. Base64 splits anywhere.
        let parts: Vec<&str> = encoded
            .as_bytes()
            .chunks(MAX_PART_CHARS)
            .map(|chunk| std::str::from_utf8(chunk).expect("base64 is ASCII"))
            .collect();
        let id = PART_IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!("{}-{id}", std::process::id());
        for (index, data) in parts.iter().enumerate() {
            let part = json!({ "id": id, "index": index, "count": parts.len(), "data": data });
            self.send(&channel, UPDATE_PART_EVENT, part).await?;
        }
        Ok(())
    }
}

/// The broadcast event each part of a large change arrives as.
pub const UPDATE_PART_EVENT: &str = "update-part";

/// The most base64 characters one broadcast carries, leaving room under
/// Reverb's default 10 KB publish limit for the envelope.
pub const MAX_PART_CHARS: usize = 6_000;

static PART_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Deserialize)]
struct OpenRequest {
    grant: String,
    name: String,
}

#[derive(Deserialize)]
struct MessageRequest {
    grant: String,
    name: String,
    data: Value,
}

// `request.json()` reads only `#[laravel::input]` types, so parse the raw body.
fn parse_body<T: serde::de::DeserializeOwned>(request: &Request) -> laravel::Result<T> {
    let body = request.content().or_abort(400)?;
    serde_json::from_slice(body).ok().or_abort(400)
}

/// `POST /api/yrby/open`: `{channel, handshake}`, or `403` for a bad grant.
pub async fn open(yrby: Inject<Yrby>, request: Request) -> laravel::Result<Json<Value>> {
    let body: OpenRequest = parse_body(&request)?;
    let engine = yrby.engine(None);
    let opened = engine
        .open(&Identity::default(), &body.grant, &body.name)
        .await
        .map_err(|error| laravel::Error::msg(error.to_string()))?
        .or_abort(403)?;
    Ok(Json(json!({
        "channel": yrby.channel(&opened.key),
        "handshake": opened.handshake,
    })))
}

/// `POST /api/yrby/message`: the replies for the sender, as a JSON array.
pub async fn message(yrby: Inject<Yrby>, request: Request) -> laravel::Result<Json<Value>> {
    let socket = request
        .header("x-socket-id")
        .filter(|socket| !socket.is_empty())
        .map(str::to_string);
    let body: MessageRequest = parse_body(&request)?;
    let key = yrby.signer.verify(&body.grant, &body.name).or_abort(403)?;
    let replies = yrby
        .engine(socket)
        .receive(&key, &body.data)
        .await
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    Ok(Json(Value::Array(replies)))
}
