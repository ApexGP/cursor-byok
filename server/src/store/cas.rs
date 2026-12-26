//! Enforces Conversation ownership during concurrent writes.
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, Transaction};

use crate::{Error, Result};

use super::{now_ms, Store};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BlobId([u8; 32]);

impl BlobId {
    pub fn digest(data: &[u8]) -> Self {
        Self(Sha256::digest(data).into())
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let value: [u8; 32] = bytes.try_into().map_err(|_| {
            Error::Protocol(format!("BlobID must be 32 bytes, got {}", bytes.len()))
        })?;
        Ok(Self(value))
    }

    pub fn from_base64(value: &str) -> Result<Self> {
        let decoded = STANDARD
            .decode(value)
            .map_err(|error| Error::Protocol(format!("invalid BlobID base64: {error}")))?;
        Self::from_bytes(&decoded)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
    pub fn to_base64(&self) -> String {
        STANDARD.encode(self.0)
    }
}

#[derive(Clone, Debug)]
pub struct BlobEdge {
    pub child: BlobId,
    pub field_name: String,
}

impl Store {
    pub async fn put_blob(&self, data: &[u8], edges: &[BlobEdge]) -> Result<BlobId> {
        let _write = self.writes.lock().await;
        let blob_id = BlobId::digest(data);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        Self::put_blob_tx(&mut tx, &blob_id, data, edges).await?;
        tx.commit().await?;
        Ok(blob_id)
    }

    pub(crate) async fn put_blob_tx(
        tx: &mut Transaction<'_, Sqlite>,
        blob_id: &BlobId,
        data: &[u8],
        edges: &[BlobEdge],
    ) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO blobs(blob_id, data, created_at_ms) VALUES (?, ?, ?)")
            .bind(blob_id.as_bytes().as_slice())
            .bind(data)
            .bind(now_ms())
            .execute(&mut **tx)
            .await?;
        for edge in edges {
            sqlx::query(
                "INSERT OR IGNORE INTO blob_edges(parent_blob_id, child_blob_id, field_name) VALUES (?, ?, ?)",
            )
            .bind(blob_id.as_bytes().as_slice())
            .bind(edge.child.as_bytes().as_slice())
            .bind(&edge.field_name)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    pub async fn get_blob(&self, blob_id: &BlobId) -> Result<Option<Vec<u8>>> {
        Ok(
            sqlx::query_scalar::<_, Vec<u8>>("SELECT data FROM blobs WHERE blob_id = ?")
                .bind(blob_id.as_bytes().as_slice())
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    pub async fn blob_closure(&self, roots: &[BlobId]) -> Result<Vec<BlobId>> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let roots_json = serde_json::to_string(
            &roots
                .iter()
                .map(|id| hex::encode(id.as_bytes()))
                .collect::<Vec<_>>(),
        )?;
        let rows = sqlx::query_scalar::<_, Vec<u8>>(
            "WITH RECURSIVE closure(blob_id) AS (
                 SELECT unhex(value) FROM json_each(?)
                 UNION
                 SELECT e.child_blob_id
                 FROM blob_edges e
                 JOIN closure c ON e.parent_blob_id = c.blob_id
             )
             SELECT blob_id FROM closure ORDER BY blob_id ASC",
        )
        .bind(roots_json)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|bytes| BlobId::from_bytes(bytes.as_slice()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut ids: Vec<BlobId>) -> Vec<BlobId> {
        ids.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
        ids
    }

    fn edge(child: &BlobId, field_name: &str) -> BlobEdge {
        BlobEdge {
            child: child.clone(),
            field_name: field_name.into(),
        }
    }

    #[tokio::test]
    async fn blob_closure_returns_empty_for_empty_roots() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("cas.db").display()
        ))
        .await
        .unwrap();

        assert!(store.blob_closure(&[]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn blob_closure_handles_cycles_and_self_loops() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("cas.db").display()
        ))
        .await
        .unwrap();

        let a = store.put_blob(b"node-a", &[]).await.unwrap();
        let b = store.put_blob(b"node-b", &[]).await.unwrap();
        let c = store.put_blob(b"node-c", &[]).await.unwrap();

        store
            .put_blob(b"node-a", &[edge(&b, "next")])
            .await
            .unwrap();
        store
            .put_blob(b"node-b", &[edge(&c, "next"), edge(&b, "self")])
            .await
            .unwrap();
        store
            .put_blob(b"node-c", &[edge(&a, "back")])
            .await
            .unwrap();

        let closure = store.blob_closure(std::slice::from_ref(&a)).await.unwrap();
        assert_eq!(closure, sorted(vec![a, b, c]));
    }

    #[tokio::test]
    async fn blob_closure_handles_multiple_roots_with_shared_subgraph() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("cas.db").display()
        ))
        .await
        .unwrap();

        let leaf = store.put_blob(b"leaf", &[]).await.unwrap();
        let shared = store
            .put_blob(b"shared", &[edge(&leaf, "leaf")])
            .await
            .unwrap();
        let only_b = store.put_blob(b"only-b", &[]).await.unwrap();
        let root_a = store
            .put_blob(b"root-a", &[edge(&shared, "shared")])
            .await
            .unwrap();
        let root_b = store
            .put_blob(
                b"root-b",
                &[edge(&shared, "shared"), edge(&only_b, "extra")],
            )
            .await
            .unwrap();
        let isolated = BlobId::digest(b"unpersisted-root");

        let closure = store
            .blob_closure(&[
                root_a.clone(),
                root_b.clone(),
                root_a.clone(),
                isolated.clone(),
            ])
            .await
            .unwrap();
        assert_eq!(
            closure,
            sorted(vec![root_a, root_b, shared, leaf, only_b, isolated])
        );
    }

    #[tokio::test]
    async fn blob_closure_handles_deep_chain() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("cas.db").display()
        ))
        .await
        .unwrap();

        const DEPTH: usize = 128;
        let mut expected = Vec::with_capacity(DEPTH);
        let mut child: Option<BlobId> = None;
        for index in (0..DEPTH).rev() {
            let payload = format!("chain-node-{index}");
            let edges = child
                .as_ref()
                .map(|target| vec![edge(target, "next")])
                .unwrap_or_default();
            let id = store.put_blob(payload.as_bytes(), &edges).await.unwrap();
            expected.push(id.clone());
            child = Some(id);
        }

        let root = child.expect("chain has at least one node");
        let closure = store
            .blob_closure(std::slice::from_ref(&root))
            .await
            .unwrap();
        assert_eq!(closure.len(), DEPTH);
        assert_eq!(closure, sorted(expected));
    }
}
