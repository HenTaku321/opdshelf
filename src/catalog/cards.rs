//! Disposable card JPEGs, separate from the catalog and from offline masters.
//! Each desktop launch uses a fresh origin, so the browser cache alone is not enough.
use super::*;
use std::{collections::HashMap, sync::Weak};
use tokio::sync::{OwnedMutexGuard, Semaphore};

pub(super) struct Cards {
    disk: Option<std::sync::Mutex<Connection>>,
    pending: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    pub loads: Semaphore,
    pub downloads: Semaphore,
    pub resize: Arc<Semaphore>,
}

impl Cards {
    pub fn new(dir: &std::path::Path) -> Self {
        let open = || -> Result<Connection> {
            let c = Connection::open(dir.join("cards.sqlite3"))?;
            c.execute_batch(
                "PRAGMA page_size=4096; PRAGMA max_page_count=16384;
                 PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
                 PRAGMA cache_size=-512; PRAGMA wal_autocheckpoint=512;
                 CREATE TABLE IF NOT EXISTS cards(key TEXT UNIQUE, etag TEXT, jpeg BLOB);",
            )?;
            Ok(c)
        };
        let disk = open().map_err(|e| tracing::warn!("card cache unavailable: {e}")).ok();
        Self {
            disk: disk.map(std::sync::Mutex::new),
            pending: Mutex::default(),
            loads: Semaphore::new(8),
            downloads: Semaphore::new(4),
            resize: Arc::new(Semaphore::new(2)),
        }
    }

    // Coalesce a book's rail/grid requests without holding up unrelated books.
    pub async fn lock(&self, id: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut pending = self.pending.lock().await;
            pending.retain(|_, v| v.strong_count() > 0);
            let slot = pending.entry(id.to_owned()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let new = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&new);
                new
            })
        };
        lock.lock_owned().await
    }

    pub async fn get(self: &Arc<Self>, key: &str) -> Option<(String, Vec<u8>)> {
        let cards = self.clone();
        let key = key.to_owned();
        tokio::task::spawn_blocking(move || {
            let c = cards.disk.as_ref()?.lock().ok()?;
            let mut stmt = c.prepare_cached("SELECT etag,jpeg FROM cards WHERE key=?").ok()?;
            stmt.query_row([key], |r| Ok((r.get(0)?, r.get(1)?))).ok()
        })
        .await
        .ok()
        .flatten()
    }

    // Called on a blocking worker. Evict in batches near 64 MiB, without
    // writing access timestamps on hits or scanning the book directories.
    pub fn put(&self, key: &str, etag: &str, bytes: &[u8]) {
        let Some(disk) = &self.disk else { return };
        let Ok(c) = disk.lock() else { return };
        let insert = || -> rusqlite::Result<()> {
            let used: u32 = c.query_row(
                "SELECT page_count-freelist_count FROM pragma_page_count,pragma_freelist_count",
                [],
                |r| r.get(0),
            )?;
            if used >= 16000 {
                c.execute(
                    "DELETE FROM cards WHERE rowid IN (SELECT rowid FROM cards ORDER BY rowid LIMIT 64)",
                    [],
                )?;
            }
            c.execute("INSERT OR REPLACE INTO cards VALUES(?,?,?)", params![key, etag, bytes])?;
            Ok(())
        };
        if let Err(err) = insert() {
            tracing::debug!("cannot cache card: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cards_survive_restart_with_distinct_sizes_and_sources() -> Result<()> {
        let dir = tempfile::tempdir()?;
        Cards::new(dir.path()).put("card2.jpg:90x135:f:1", "tag", b"image");
        let cache = Arc::new(Cards::new(dir.path()));
        assert_eq!(
            cache.get("card2.jpg:90x135:f:1").await,
            Some(("tag".into(), b"image".to_vec()))
        );
        assert!(cache.get("card2.jpg:90x135:f:2").await.is_none());
        assert!(cache.get("card2.jpg:80x120:f:1").await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn only_duplicate_sources_wait_on_each_other() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cards::new(dir.path());
        let first = cache.lock("a").await;
        let _second = tokio::time::timeout(Duration::from_secs(1), cache.lock("b")).await?;
        assert!(futures_util::FutureExt::now_or_never(cache.lock("a")).is_none());
        drop(first);
        let _same = tokio::time::timeout(Duration::from_secs(1), cache.lock("a")).await?;
        Ok(())
    }
}
