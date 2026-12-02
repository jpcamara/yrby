//! A [`DocumentStore`] in the app's database, through `laravel::db`: yrby-rails'
//! storage, in `y_documents` and `y_document_updates`.

use laravel::db::{self, Driver};
use yrby_core::compaction::{self, Compaction};
use yrby_core::store::{DocumentStore, StoreError};

/// How many tail rows trigger a compaction, as in yrby-rails.
pub const DEFAULT_COMPACT_EVERY: i64 = 64;

/// An append inserts one tail row. Once a document has `compact_every` rows,
/// the append also compacts: under a row lock, it merges the snapshot with
/// every row it read and deletes exactly those rows. A row past a causal gap
/// is merged in, gap and all, and heals when the missing update arrives (see
/// [`yrby_core::compaction`]). The handshake is answered from the stored rows
/// and the snapshot's stored state vector, without building the document.
#[derive(Clone)]
pub struct DatabaseStore {
    compact_every: i64,
}

impl Default for DatabaseStore {
    fn default() -> Self {
        Self {
            compact_every: DEFAULT_COMPACT_EVERY,
        }
    }
}

fn error(error: laravel::Error) -> StoreError {
    error.to_string().into()
}

fn plain(error: impl std::fmt::Display) -> laravel::Error {
    laravel::Error::msg(error.to_string())
}

impl DatabaseStore {
    pub fn compact_every(mut self, rows: i64) -> Self {
        self.compact_every = rows.max(1);
        self
    }

    async fn document_id(key: &str) -> Result<Option<i64>, StoreError> {
        db::query!("SELECT id FROM y_documents WHERE key = {key}")
            .scalar::<i64>()
            .await
            .map_err(error)
    }

    /// The document's id, inserting a key-only row on first use. Two racing
    /// first appends both insert; the unique key makes one a no-op.
    async fn document_id_or_create(key: &str) -> Result<i64, StoreError> {
        if let Some(id) = Self::document_id(key).await? {
            return Ok(id);
        }
        let now = laravel::now();
        db::query!(
            "INSERT INTO y_documents (key, created_at, updated_at) VALUES ({key}, {now}, {now}) \
             ON CONFLICT (key) DO NOTHING"
        )
        .statement()
        .await
        .map_err(error)?;
        Self::document_id(key)
            .await?
            .ok_or_else(|| format!("document {key:?} vanished after insert").into())
    }

    /// The tail, read before the snapshot (see [`compaction::merged_state`]).
    async fn tail(id: i64) -> Result<Vec<Vec<u8>>, StoreError> {
        db::query!("SELECT payload FROM y_document_updates WHERE document_id = {id} ORDER BY id")
            .select_as::<Vec<u8>>()
            .await
            .map_err(error)
    }

    async fn snapshot(id: i64) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(db::query!("SELECT state FROM y_documents WHERE id = {id}")
            .select_as::<Option<Vec<u8>>>()
            .await
            .map_err(error)?
            .into_iter()
            .next()
            .flatten())
    }

    /// Fold the document's tail into its snapshot. Safe to run concurrently
    /// with appends: a row that lands mid-compaction is not read, so it
    /// survives and compacts next time.
    pub async fn compact(&self, document_id: i64) -> Result<(), StoreError> {
        db::transaction(async |tx| {
            // Serialize racing compactions on the document row. SQLite has no
            // row locks; its write lock serializes the transactions instead.
            let row = match tx.driver() {
                Driver::Sqlite => {
                    db::query!(tx, "SELECT state FROM y_documents WHERE id = {document_id}")
                        .select_as::<Option<Vec<u8>>>()
                        .await?
                }
                _ => {
                    db::query!(
                        tx,
                        "SELECT state FROM y_documents WHERE id = {document_id} FOR UPDATE"
                    )
                    .select_as::<Option<Vec<u8>>>()
                    .await?
                }
            };
            let Some(state) = row.into_iter().next() else {
                return Ok(());
            };
            let rows = db::query!(
                tx,
                "SELECT id, payload FROM y_document_updates WHERE document_id = {document_id} ORDER BY id"
            )
            .select_as::<(i64, Vec<u8>)>()
            .await?;
            if rows.is_empty() {
                return Ok(());
            }
            let Compaction {
                state,
                state_vector,
                delete,
            } = tokio::task::spawn_blocking(move || compaction::compact(state.as_deref(), &rows))
                .await
                .map_err(plain)?
                .map_err(plain)?;

            let now = laravel::now();
            db::query!(
                tx,
                "UPDATE y_documents SET state = {state}, state_vector = {state_vector}, \
                 updated_at = {now} WHERE id = {document_id}"
            )
            .update()
            .await?;
            db::query!(tx, "DELETE FROM y_document_updates WHERE id IN ({...delete})")
                .delete()
                .await?;
            Ok(())
        })
        .await
        .map_err(error)
    }
}

#[async_trait::async_trait]
impl DocumentStore for DatabaseStore {
    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(id) = Self::document_id(key).await? else {
            return Ok(None);
        };
        let tail = Self::tail(id).await?;
        let state = Self::snapshot(id).await?;
        Ok(
            tokio::task::spawn_blocking(move || compaction::merged_state(state.as_deref(), &tail))
                .await??,
        )
    }

    async fn append(&self, key: &str, update: &[u8]) -> Result<(), StoreError> {
        let id = Self::document_id_or_create(key).await?;
        let payload = update.to_vec();
        let now = laravel::now();
        db::query!(
            "INSERT INTO y_document_updates (document_id, payload, created_at) \
             VALUES ({id}, {payload}, {now})"
        )
        .insert()
        .await
        .map_err(error)?;

        // The trigger is at-or-over: concurrent appends can jump past it.
        let rows = db::query!("SELECT COUNT(*) FROM y_document_updates WHERE document_id = {id}")
            .scalar::<i64>()
            .await
            .map_err(error)?
            .unwrap_or(0);
        if rows >= self.compact_every {
            // The update is already durable, so the append has succeeded. A
            // failed compaction only leaves the tail longer; the next append
            // over the threshold tries again.
            if let Err(error) = self.compact(id).await {
                tracing::warn!(key, %error, "[yrby] compaction failed; will retry on a later append");
            }
        }
        Ok(())
    }

    async fn sync_state(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(id) = Self::document_id(key).await? else {
            return Ok(Some(compaction::sync_state(None, &[])?));
        };
        let tail = Self::tail(id).await?;
        let stored = db::query!("SELECT state_vector FROM y_documents WHERE id = {id}")
            .select_as::<Option<Vec<u8>>>()
            .await
            .map_err(error)?
            .into_iter()
            .next()
            .flatten();
        // Without a stored state vector, read it from the snapshot's bytes.
        let state_vector = match stored {
            Some(sv) => Some(sv),
            None => Self::snapshot(id)
                .await?
                .map(|state| yrby_core::protocol::state_vector_of(&state))
                .transpose()?,
        };
        Ok(Some(
            tokio::task::spawn_blocking(move || {
                compaction::sync_state(state_vector.as_deref(), &tail)
            })
            .await??,
        ))
    }

    async fn sync_diff(
        &self,
        key: &str,
        state_vector: &[u8],
    ) -> Result<Option<Vec<Vec<u8>>>, StoreError> {
        let (tail, state) = match Self::document_id(key).await? {
            Some(id) => (Self::tail(id).await?, Self::snapshot(id).await?),
            None => (Vec::new(), None),
        };
        let state_vector = state_vector.to_vec();
        Ok(Some(
            tokio::task::spawn_blocking(move || {
                compaction::sync_diff(state.as_deref(), &tail, &state_vector)
            })
            .await??,
        ))
    }
}
