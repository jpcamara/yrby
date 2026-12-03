//! The server side of a yrby document, for any transport.
//!
//! A transport (anycable-go's RPC, a WebSocket route, a test harness) owns
//! the connections. For each subscription it calls [`DocumentEngine::open`]
//! once, and [`DocumentEngine::receive`] for every message after that. The
//! engine never holds a document between calls: it loads from the
//! [`DocumentStore`] whenever it serves state, so any process can serve any
//! document.
//!
//! The messages are yrby's JSON envelope around y-protocols frames, in base64:
//! `{update, id}` from a client, `{update}` to subscribers, and `{ack: id}`
//! back to the sender once its change is stored and relayed.
//!
//! What the engine leaves to the transport:
//!
//! - **Subscribe the client to the relay before answering its sync
//!   request.** A change stored and relayed between the two would otherwise
//!   reach the client by neither path.
//! - **`receive` trusts its `key`.** Pass the key [`DocumentEngine::open`]
//!   returned, from state the client can't change, or authorize each call
//!   yourself.
//! - **A grant is checked when a document opens, not after.** A subscription
//!   that outlives its grant keeps working until the transport ends it.
//! - **A change is stored before it is relayed.** If the relay fails, or the
//!   call is dropped between the two, the change is stored and nobody was
//!   told. The sender, never acknowledged, sends it again, and the store
//!   sees it twice. Peers that missed it get it when they next sync.
//! - **The frame cap bounds bytes, not work.** Every frame is checked before
//!   it is decoded (see [`protocol`]), so what one costs is in proportion to
//!   its size, but the proportion is large: see [`DEFAULT_MAX_FRAME_BYTES`].
//!   The engine decodes on the task that called it and limits neither how
//!   many frames are in flight nor how often a client sends one. The cap is
//!   on the frame alone: the rest of the message, the `id` that is echoed in
//!   the acknowledgment included, is as large as the transport lets it be.
//! - **Presence is relayed as it was sent.** An awareness frame is checked
//!   for shape and passed on. Nothing ties an entry to the connection it
//!   came from, so any subscriber can write or clear the entry of any client
//!   id. That is how y-protocols works (a client clears the entry of a peer
//!   that timed out), and a client id is whatever the client says it is. Show
//!   who is here from what the server knows about a connection, not from an
//!   awareness state's say-so.
//!
//! A change is stored once it decodes safely, without building the document:
//! whether it fits the rest is not known until its dependencies arrive, and a
//! change that waits on one is kept. So a client can store an item that has
//! no place in the document. [`compaction`](crate::compaction) and the engine
//! read such an item as Yjs does, as collected content, so the document can
//! still be built (see
//! [`buildable_update`](crate::protocol::buildable_update)).

use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use yrs::sync::{Message, SyncMessage};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{Doc, ReadTxn, Transact, Update};

use crate::grant::GrantSigner;
use crate::protocol;
use crate::store::DocumentStore;

pub type EngineError = Box<dyn std::error::Error + Send + Sync>;

/// Largest incoming frame, in decoded bytes, unless configured otherwise:
/// room for a large first SyncStep2.
///
/// The cap is on bytes received. What a frame costs to handle is a multiple
/// of them, and not a small one: yrs holds a decoded update in many times
/// its encoded size, around a hundred times for the densest content, and
/// the time to decode and merge it grows with its size. A frame at the cap
/// can therefore cost hundreds of megabytes for as long as it is being
/// handled. Lower the cap with
/// [`max_frame_bytes`](DocumentEngine::max_frame_bytes) if documents are
/// small, and bound how many frames are handled at once in the transport.
pub const DEFAULT_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// Who is on the other end of a connection, as the transport identified them:
/// for anycable-go, its connection identifiers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Identity {
    pub identifiers: Value,
}

impl Identity {
    pub fn new(identifiers: Value) -> Self {
        Self { identifiers }
    }

    /// A string identifier, such as `get("user")`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.identifiers.get(name).and_then(Value::as_str)
    }
}

/// Decides which document a subscription opens.
///
/// [`GrantSigner`] is one: it opens the document whose key is the grant's
/// subject. See [`grant`](crate::grant) for what that asks of the subject.
#[async_trait]
pub trait DocumentAuthorizer: Send + Sync + 'static {
    /// The document key the `grant` opens for attribute `name`, or `None` to
    /// refuse. `identity` is the connection's, for a policy that also checks
    /// the current user.
    async fn authorize(&self, identity: &Identity, grant: &str, name: &str) -> Option<String>;
}

#[async_trait]
impl DocumentAuthorizer for GrantSigner {
    async fn authorize(&self, _identity: &Identity, grant: &str, name: &str) -> Option<String> {
        self.verify(grant, name)
    }
}

/// Delivers a message to every subscriber of a document. A transport that
/// can leave the sender out should; a sender that hears its own change
/// applies it again, which does nothing. Returns once the transport has
/// accepted it.
#[async_trait]
pub trait Relay: Send + Sync + 'static {
    async fn relay(&self, key: &str, message: String) -> Result<(), EngineError>;
}

/// A subscription the engine has accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    /// The document the grant opened. Pass it to every later
    /// [`DocumentEngine::receive`], from state the client cannot change.
    pub key: String,
    /// The first message for the client: the server's SyncStep1, which also
    /// asks the client for anything the store is missing.
    pub handshake: Value,
}

/// yrby's sync loop. See the [module docs](self).
#[derive(Clone)]
pub struct DocumentEngine {
    store: Arc<dyn DocumentStore>,
    relay: Arc<dyn Relay>,
    authorizer: Arc<dyn DocumentAuthorizer>,
    max_frame_bytes: Option<usize>,
}

impl std::fmt::Debug for DocumentEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DocumentEngine")
            .field("max_frame_bytes", &self.max_frame_bytes)
            .finish_non_exhaustive()
    }
}

// What a frame did, for the acknowledgment: only a recorded change is acked.
#[derive(Debug, PartialEq)]
enum Outcome {
    Recorded,
    Noop,
}

impl DocumentEngine {
    pub fn new(
        store: Arc<dyn DocumentStore>,
        relay: Arc<dyn Relay>,
        authorizer: Arc<dyn DocumentAuthorizer>,
    ) -> Self {
        Self {
            store,
            relay,
            authorizer,
            max_frame_bytes: Some(DEFAULT_MAX_FRAME_BYTES),
        }
    }

    /// Drop frames larger than `bytes` once decoded; `None` removes the cap.
    /// A dropped update is never acked, so the client retries it forever:
    /// keep the cap above any legitimate update. See
    /// [`DEFAULT_MAX_FRAME_BYTES`] for what the cap does and doesn't bound.
    pub fn max_frame_bytes(mut self, bytes: Option<usize>) -> Self {
        self.max_frame_bytes = bytes;
        self
    }

    /// Open the document `grant` names, as attribute `name`, for `identity`.
    /// `None` refuses the subscription.
    pub async fn open(
        &self,
        identity: &Identity,
        grant: &str,
        name: &str,
    ) -> Result<Option<Opened>, EngineError> {
        let Some(key) = self.authorizer.authorize(identity, grant, name).await else {
            tracing::info!(name, "[yrby] subscription rejected");
            return Ok(None);
        };
        // Our SyncStep1 asks the joining client for everything beyond the
        // stored state. A store that can answers from its rows; otherwise the
        // document is loaded.
        let sv = match self.store.sync_state(&key).await? {
            Some(sv) => protocol::decode_sv(&sv)?,
            None => self.load_doc(&key).await?.transact().state_vector(),
        };
        let step1 = Message::Sync(SyncMessage::SyncStep1(sv)).encode_v1();
        Ok(Some(Opened {
            key,
            handshake: envelope(&step1),
        }))
    }

    /// Handle one message from a client subscribed to `key`. Returns the
    /// messages for that client alone: a sync reply, an acknowledgment, or
    /// nothing. Changes for everyone go out through the [`Relay`].
    ///
    /// An error means the message was not handled: a change was neither
    /// relayed nor acknowledged, and the client will send it again.
    pub async fn receive(&self, key: &str, data: &Value) -> Result<Vec<Value>, EngineError> {
        let Some(encoded) = data.get("update").and_then(Value::as_str) else {
            return Ok(Vec::new());
        };
        let id = data.get("id").filter(|id| !id.is_null());

        // Drop an oversized frame before decoding it (base64 is about 4/3 the
        // decoded size) and again after.
        if let Some(cap) = self.max_frame_bytes
            && encoded.len() > cap * 4 / 3 + 4
        {
            tracing::warn!(
                key,
                ?id,
                "[yrby] dropped frame: encoded {}B exceeds max_frame_bytes {cap}B",
                encoded.len()
            );
            return Ok(Vec::new());
        }
        let Ok(bytes) = STANDARD.decode(encoded) else {
            tracing::debug!(key, ?id, "[yrby] dropped frame: not valid base64");
            return Ok(Vec::new());
        };
        if let Some(cap) = self.max_frame_bytes
            && bytes.len() > cap
        {
            tracing::warn!(
                key,
                ?id,
                "[yrby] dropped frame: decoded {}B exceeds max_frame_bytes {cap}B",
                bytes.len()
            );
            return Ok(Vec::new());
        }

        let mut replies = Vec::new();
        let outcome = self
            .handle_frame(key, encoded, &bytes, &mut replies)
            .await?;
        // Acked only once recorded and relayed. The ack goes to the sender alone.
        if let (Some(id), Outcome::Recorded) = (id, outcome) {
            replies.push(json!({ "ack": id }));
        }
        Ok(replies)
    }

    async fn load_doc(&self, key: &str) -> Result<Doc, EngineError> {
        let doc = Doc::new();
        if let Some(state) = self.store.load(key).await? {
            // Checked before yrs decodes it, and in the form a document
            // can be built from, whatever the store returned.
            let state = protocol::buildable_update(&state)?;
            doc.transact_mut()
                .apply_update(Update::decode_v1(&state)?)?;
        }
        Ok(doc)
    }

    async fn distribute(&self, key: &str, encoded: &str) -> Result<(), EngineError> {
        self.relay
            .relay(key, json!({ "update": encoded }).to_string())
            .await
    }

    async fn handle_frame(
        &self,
        key: &str,
        encoded: &str,
        bytes: &[u8],
        replies: &mut Vec<Value>,
    ) -> Result<Outcome, EngineError> {
        match protocol::classify_message(bytes) {
            // SyncStep1: answer with everything the client lacks, from the store.
            1 => {
                let Ok(Message::Sync(SyncMessage::SyncStep1(sv))) = Message::decode_v1(bytes)
                else {
                    return Ok(Outcome::Noop);
                };
                // From the stored rows when the store can, as several updates;
                // otherwise from the loaded document: its full state, pending
                // included, as Yjs' encodeStateAsUpdate does. A peer parks a
                // pending struct and heals it the same way. The last part goes
                // out as the SyncStep2 and the others as updates before it:
                // a client counts itself synced at the SyncStep2, so it must
                // already hold everything else. Updates apply in any order.
                let parts = match self.store.sync_diff(key, &sv.encode_v1()).await? {
                    Some(parts) => parts,
                    None => vec![
                        self.load_doc(key)
                            .await?
                            .transact()
                            .encode_state_as_update_v1(&sv),
                    ],
                };
                let last = parts.len().saturating_sub(1);
                for (index, part) in parts.into_iter().enumerate() {
                    let message = if index == last {
                        SyncMessage::SyncStep2(part)
                    } else {
                        SyncMessage::Update(part)
                    };
                    replies.push(envelope(&Message::Sync(message).encode_v1()));
                }
                Ok(Outcome::Noop)
            }
            // A document change: record, then relay, then (in the caller) ack.
            2 => match protocol::merged_doc_update(bytes) {
                Ok(Some(update)) => {
                    self.store.append(key, &update).await?;
                    // A client's SyncStep2 answers the server's SyncStep1 and
                    // is meant for the server. Peers get it as a plain
                    // update, so the only SyncStep2 a client ever receives is
                    // the server's answer to its own request, which is how
                    // it knows it has loaded. Relayed as it came, it would
                    // tell a client that has just joined, and has nothing
                    // yet, that it is synced.
                    if is_sync_step2(bytes) {
                        let relayed = Message::Sync(SyncMessage::Update(update)).encode_v1();
                        self.distribute(key, &STANDARD.encode(relayed)).await?;
                    } else {
                        self.distribute(key, encoded).await?;
                    }
                    Ok(Outcome::Recorded)
                }
                Ok(None) => Ok(Outcome::Noop),
                Err(error) => {
                    tracing::debug!(key, %error, "[yrby] dropped frame: unreadable update");
                    Ok(Outcome::Noop)
                }
            },
            // Awareness sent as a message, by a client or transport with no
            // client-to-client path: relay it, never store it.
            3 => {
                self.distribute(key, encoded).await?;
                Ok(Outcome::Noop)
            }
            _ => Ok(Outcome::Noop),
        }
    }
}

// A sync frame is the message type (0), then which sync message it is: 0 a
// SyncStep1, 1 a SyncStep2, 2 an Update. Both are one byte for these values.
fn is_sync_step2(frame: &[u8]) -> bool {
    frame.get(1) == Some(&1)
}

fn envelope(frame: &[u8]) -> Value {
    json!({ "update": STANDARD.encode(frame) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;
    use std::sync::Mutex;
    use yrs::{GetString, StateVector, Text};

    const SECRET: &str = "a grant secret of thirty-two bytes or more";

    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, String)>>);

    #[async_trait]
    impl Relay for Recorder {
        async fn relay(&self, key: &str, message: String) -> Result<(), EngineError> {
            self.0.lock().unwrap().push((key.to_string(), message));
            Ok(())
        }
    }

    // The engine with no transport at all: open, edit, sync, as a WebSocket
    // route or any other transport would drive it.
    #[tokio::test]
    async fn drives_a_document_without_a_transport() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let signer = GrantSigner::new(SECRET);
        let engine = DocumentEngine::new(store.clone(), relay.clone(), Arc::new(signer.clone()));
        let identity = Identity::new(json!({ "user": "ada" }));
        assert_eq!(identity.get("user"), Some("ada"));

        assert_eq!(
            engine.open(&identity, "forged", "body").await.unwrap(),
            None
        );
        let opened = engine
            .open(&identity, &signer.sign("doc-1", "body", 60), "body")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(opened.key, "doc-1");
        let step1 = STANDARD
            .decode(opened.handshake["update"].as_str().unwrap())
            .unwrap();
        assert_eq!(protocol::classify_message(&step1), 1);

        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        let update = {
            let mut txn = doc.transact_mut();
            text.insert(&mut txn, 0, "hello");
            txn.encode_update_v1()
        };
        let frame = STANDARD.encode(Message::Sync(SyncMessage::Update(update)).encode_v1());
        let replies = engine
            .receive("doc-1", &json!({ "update": frame, "id": 3 }))
            .await
            .unwrap();
        assert_eq!(replies, vec![json!({ "ack": 3 })]);
        assert_eq!(store.len("doc-1"), 1);
        // Relayed to the document's subscribers exactly as it came.
        let (relayed_to, relayed) = relay.0.lock().unwrap()[0].clone();
        assert_eq!(relayed_to, "doc-1");
        assert_eq!(relayed, json!({ "update": frame }).to_string());

        let client_step1 =
            Message::Sync(SyncMessage::SyncStep1(Doc::new().transact().state_vector())).encode_v1();
        let replies = engine
            .receive("doc-1", &json!({ "update": STANDARD.encode(client_step1) }))
            .await
            .unwrap();
        let reply = STANDARD
            .decode(replies[0]["update"].as_str().unwrap())
            .unwrap();
        let Message::Sync(SyncMessage::SyncStep2(state)) = Message::decode_v1(&reply).unwrap()
        else {
            panic!("expected SyncStep2");
        };
        let served = Doc::new();
        served
            .transact_mut()
            .apply_update(Update::decode_v1(&state).unwrap())
            .unwrap();
        let text = served.get_or_insert_text("t");
        assert_eq!(text.get_string(&served.transact()), "hello");
    }

    fn relayed_frames(relay: &Recorder) -> Vec<Vec<u8>> {
        relay
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| {
                let message: Value = serde_json::from_str(message).unwrap();
                STANDARD
                    .decode(message["update"].as_str().unwrap())
                    .unwrap()
            })
            .collect()
    }

    // A client that reconnects with edits made offline answers the server's
    // SyncStep1 with a SyncStep2 that carries them. Everyone else has to get
    // those edits, but not as a SyncStep2: a client counts itself synced when
    // it receives one, and one that has just joined would stop waiting for
    // the server's answer with an empty document.
    #[tokio::test]
    async fn a_clients_sync_step2_reaches_peers_as_an_update() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let engine = DocumentEngine::new(
            store.clone(),
            relay.clone(),
            Arc::new(GrantSigner::new(SECRET)),
        );

        let offline = Doc::new();
        let text = offline.get_or_insert_text("t");
        text.insert(&mut offline.transact_mut(), 0, "written offline");
        let edits = offline
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let step2 = Message::Sync(SyncMessage::SyncStep2(edits.clone())).encode_v1();
        assert!(is_sync_step2(&step2));

        let replies = engine
            .receive(
                "doc-1",
                &json!({ "update": STANDARD.encode(&step2), "id": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(replies, vec![json!({ "ack": 1 })], "stored and acked");
        assert_eq!(store.len("doc-1"), 1);

        let relayed = relayed_frames(&relay);
        assert_eq!(relayed.len(), 1);
        assert!(!is_sync_step2(&relayed[0]));
        let Message::Sync(SyncMessage::Update(update)) = Message::decode_v1(&relayed[0]).unwrap()
        else {
            panic!("a peer must get an Update, not a SyncStep2");
        };
        // The same edits, so a peer that applies it has what the client wrote.
        let peer = Doc::new();
        peer.transact_mut()
            .apply_update(Update::decode_v1(&update).unwrap())
            .unwrap();
        let text = peer.get_or_insert_text("t");
        assert_eq!(text.get_string(&peer.transact()), "written offline");
    }

    // The empty SyncStep2 of an ordinary handshake changes nothing, so it is
    // neither stored, relayed nor acknowledged.
    #[tokio::test]
    async fn an_empty_sync_step2_is_not_stored_relayed_or_acked() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let engine = DocumentEngine::new(
            store.clone(),
            relay.clone(),
            Arc::new(GrantSigner::new(SECRET)),
        );
        let nothing = Doc::new()
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let step2 = Message::Sync(SyncMessage::SyncStep2(nothing)).encode_v1();
        let replies = engine
            .receive(
                "doc-1",
                &json!({ "update": STANDARD.encode(step2), "id": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(replies, Vec::<Value>::new());
        assert_eq!(store.len("doc-1"), 0);
        assert!(relay.0.lock().unwrap().is_empty());
    }

    // Presence is relayed to everyone and never stored or acknowledged.
    #[tokio::test]
    async fn awareness_is_relayed_and_never_stored() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let engine = DocumentEngine::new(
            store.clone(),
            relay.clone(),
            Arc::new(GrantSigner::new(SECRET)),
        );
        let mut awareness = yrs::sync::Awareness::new(Doc::new());
        awareness.set_local_state("{\"user\":\"ada\"}").unwrap();
        let frame = Message::Awareness(awareness.update().unwrap()).encode_v1();
        assert_eq!(
            protocol::classify_message(&frame),
            protocol::FRAME_AWARENESS
        );

        let replies = engine
            .receive(
                "doc-1",
                &json!({ "update": STANDARD.encode(&frame), "id": 9 }),
            )
            .await
            .unwrap();
        assert_eq!(replies, Vec::<Value>::new(), "presence is never acked");
        assert_eq!(store.len("doc-1"), 0);
        assert_eq!(relayed_frames(&relay), vec![frame]);
    }

    fn var(mut n: u64, out: &mut Vec<u8>) {
        while n >= 0x80 {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
    }

    fn update_frame(update: Vec<u8>) -> Vec<u8> {
        Message::Sync(SyncMessage::Update(update)).encode_v1()
    }

    // A message type, then a buffer that declares `count` entries and has
    // none: a state vector (after the sync type) or an awareness update.
    fn counting_frame(header: &[u8], count: u64) -> Vec<u8> {
        let mut declared = Vec::new();
        var(count, &mut declared);
        let mut frame = header.to_vec();
        var(declared.len() as u64, &mut frame);
        frame.extend(declared);
        frame
    }

    // Frames that fail the checks in `protocol`. Each is dropped: nothing
    // stored, nothing relayed, nothing acknowledged, and no error.
    #[tokio::test]
    async fn hostile_frames_are_dropped() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let engine = DocumentEngine::new(
            store.clone(),
            relay.clone(),
            Arc::new(GrantSigner::new(SECRET)),
        );

        // One value nested far past the limit.
        let mut deep = vec![1, 1, 1, 0, 8, 1, 1, b't', 1];
        deep.extend([117, 1].repeat(100_000));
        deep.extend([126, 0]);
        // A client id and a clock past their limits.
        let mut big_client = vec![1, 1];
        var(protocol::MAX_CLIENT_ID + 1, &mut big_client);
        big_client.extend([0, 4, 1, 1, b't', 1, b'x', 0]);
        let mut far_clock = vec![1, 1, 1];
        var(u64::from(protocol::MAX_CLOCK), &mut far_clock);
        far_clock.extend([4, 1, 1, b't', 2, b'x', b'y', 0]);
        // A count of entries with no entries behind it.
        let mut many = Vec::new();
        var(u64::from(u32::MAX), &mut many);
        // Presence for a client id past the limit.
        let mut presence = vec![1];
        var(protocol::MAX_CLIENT_ID + 1, &mut presence);
        presence.extend([1, 2, b'{', b'}']);
        let mut awareness = vec![1, presence.len() as u8];
        awareness.extend(presence);

        let frames = [
            ("deep nesting", update_frame(deep)),
            ("clients of an update", update_frame(many.clone())),
            (
                "blocks of a client",
                update_frame([&[1], &many[..], &[1, 0]].concat()),
            ),
            (
                "state vector entries",
                counting_frame(&[0, 0], u64::from(u32::MAX)),
            ),
            (
                "awareness entries",
                counting_frame(&[1], u64::from(u32::MAX)),
            ),
            ("client id", update_frame(big_client)),
            ("clock", update_frame(far_clock)),
            ("awareness client id", awareness),
            (
                "one client twice",
                update_frame(vec![2, 1, 5, 0, 0, 1, 1, 5, 0, 0, 1, 0]),
            ),
            (
                "legacy content",
                update_frame(vec![1, 1, 5, 0, 2, 1, 1, b't', 1, 1, b'1', 1, b'2', 0]),
            ),
        ];
        for (what, frame) in frames {
            let message = json!({ "update": STANDARD.encode(&frame), "id": 1 });
            // On a spawned task, as a server runs it.
            let engine = engine.clone();
            let replies = tokio::spawn(async move { engine.receive("doc-1", &message).await })
                .await
                .expect("the task survived")
                .unwrap();
            assert_eq!(replies, Vec::<Value>::new(), "{what}");
            assert_eq!(store.len("doc-1"), 0, "{what}");
            assert!(relay.0.lock().unwrap().is_empty(), "{what}");
        }
    }

    // A store with only what the trait requires: the engine loads the
    // document and builds it to answer a handshake.
    #[derive(Default)]
    struct LoadAndAppend(MemoryStore);

    #[async_trait]
    impl DocumentStore for LoadAndAppend {
        async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, crate::store::StoreError> {
            self.0.load(key).await
        }

        async fn append(&self, key: &str, update: &[u8]) -> Result<(), crate::store::StoreError> {
            self.0.append(key, update).await
        }
    }

    // The store as a load returns it, and nothing else: no merging through
    // `compaction`, so nothing has made the state buildable but the engine.
    struct Fixed(Vec<u8>);

    #[async_trait]
    impl DocumentStore for Fixed {
        async fn load(&self, _key: &str) -> Result<Option<Vec<u8>>, crate::store::StoreError> {
            Ok(Some(self.0.clone()))
        }

        async fn append(&self, _key: &str, _update: &[u8]) -> Result<(), crate::store::StoreError> {
            Ok(())
        }
    }

    // An item that names a run of text as its parent has no place in the
    // document, and can't be refused on arrival (see
    // `protocol::buildable_update`). The document still opens, syncs, and
    // builds.
    #[tokio::test]
    async fn an_item_with_no_place_in_the_document_does_not_cost_the_document() {
        let ada = Doc::with_client_id(1);
        let text = ada.get_or_insert_text("t");
        text.insert(&mut ada.transact_mut(), 0, "hello");
        let honest = ada
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        // Client 66: "x", inside Ada's text.
        let orphan = vec![1, 1, 66, 0, 4, 0, 1, 0, 1, b'x', 0];
        let unbuildable = yrs::merge_updates_v1([&honest, &orphan]).unwrap();
        assert!(
            Doc::new()
                .transact_mut()
                .apply_update(Update::decode_v1(&unbuildable).unwrap())
                .is_err(),
            "yrs builds it now"
        );

        let stores: [(&str, Arc<dyn DocumentStore>); 3] = [
            ("load and append", Arc::new(LoadAndAppend::default())),
            ("answering from rows", Arc::new(MemoryStore::new())),
            ("a state as stored", Arc::new(Fixed(unbuildable.clone()))),
        ];
        for (what, store) in stores {
            let signer = GrantSigner::new(SECRET);
            let engine = DocumentEngine::new(
                store.clone(),
                Arc::new(Recorder::default()),
                Arc::new(signer.clone()),
            );
            for (id, update) in [(1, &honest), (2, &orphan)] {
                let frame = STANDARD.encode(update_frame(update.clone()));
                let replies = engine
                    .receive("doc-1", &json!({ "update": frame, "id": id }))
                    .await
                    .unwrap();
                assert_eq!(replies, vec![json!({ "ack": id })], "{what}");
            }

            let grant = signer.sign("doc-1", "body", 60);
            let opened = engine.open(&Identity::default(), &grant, "body").await;
            assert!(opened.unwrap().is_some(), "{what}: opens");

            let step1 = Message::Sync(SyncMessage::SyncStep1(StateVector::default())).encode_v1();
            let replies = engine
                .receive("doc-1", &json!({ "update": STANDARD.encode(step1) }))
                .await
                .unwrap();
            assert!(!replies.is_empty(), "{what}: answers a sync request");

            // And what a server-side reader loads builds, with Ada's text.
            // (`Fixed` returns its bytes untouched: a reader of such a
            // store calls `buildable_update` itself, as the engine does.)
            let loaded = store.load("doc-1").await.unwrap().unwrap();
            let doc = Doc::new();
            doc.transact_mut()
                .apply_update(
                    Update::decode_v1(&protocol::buildable_update(&loaded).unwrap()).unwrap(),
                )
                .unwrap();
            let loaded_text = doc.get_or_insert_text("t");
            assert_eq!(loaded_text.get_string(&doc.transact()), "hello", "{what}");
        }
    }

    // A change whose dependency hasn't arrived is a change: stored exactly
    // as sent, relayed, and acknowledged.
    #[tokio::test]
    async fn a_change_waiting_on_another_is_stored_as_sent() {
        let store = Arc::new(MemoryStore::new());
        let relay = Arc::new(Recorder::default());
        let engine = DocumentEngine::new(
            store.clone(),
            relay.clone(),
            Arc::new(GrantSigner::new(SECRET)),
        );
        let doc = Doc::with_client_id(1);
        let text = doc.get_or_insert_text("t");
        let mut updates = Vec::new();
        for word in ["one ", "two ", "three"] {
            let mut txn = doc.transact_mut();
            text.push(&mut txn, word);
            updates.push(txn.encode_update_v1());
        }
        // The third without the second.
        for (id, update) in [(1, &updates[0]), (3, &updates[2])] {
            let frame = update_frame(update.clone());
            let replies = engine
                .receive(
                    "doc-1",
                    &json!({ "update": STANDARD.encode(&frame), "id": id }),
                )
                .await
                .unwrap();
            assert_eq!(replies, vec![json!({ "ack": id })]);
            assert_eq!(relayed_frames(&relay).last(), Some(&frame));
        }
        assert_eq!(store.len("doc-1"), 2);
        let loaded = store.load("doc-1").await.unwrap().unwrap();
        let expected = yrs::merge_updates_v1([&updates[0], &updates[2]]).unwrap();
        assert_eq!(loaded, expected, "the gap is stored, not dropped");
    }
}
