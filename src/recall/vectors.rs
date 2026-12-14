//! Local BGE via the same inference backend as document search. No provider,
//! model download, permanent model copy, or plaintext transcript projection.
use super::rank::Candidate;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags};
use std::{path::Path, time::Duration};

const MAGIC: i64 = 0x54435239;

fn open(root: &Path, write: bool) -> Result<Connection> {
    let path = root.join("recall-v1.sqlite");
    if write && !path.try_exists()? {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&path)?;
    }
    let info = path.symlink_metadata()?;
    ensure!(info.is_file(), "Expected an ordinary cache file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            info.mode() & 0o077 == 0 && info.nlink() == 1,
            "Expected a private cache"
        );
    }
    let flags = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_millis(100))?;
    db.pragma_update(None, "trusted_schema", false)?;
    if write && info.len() == 0 {
        db.pragma_update(None, "application_id", MAGIC)?;
    }
    ensure!(
        db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))? == MAGIC,
        "Unrecognized vector cache"
    );
    if write {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS embeddings (
             hash TEXT PRIMARY KEY NOT NULL, vector BLOB NOT NULL, checksum TEXT NOT NULL
        )",
        )?;
    }
    Ok(db)
}

/// Even a keyword-only build can clear an older inference cache. Updating
/// the generation invalidates a concurrent search's in-flight result batch.
pub(crate) fn clear_cache(root: &Path) -> Result<()> {
    if !root.join("recall-v1.sqlite").try_exists()? {
        return Ok(());
    }
    let mut db = open(root, true)?;
    db.pragma_update(None, "secure_delete", true)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let generation: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    tx.pragma_update(None, "user_version", generation.wrapping_add(1))?;
    tx.execute("DELETE FROM embeddings", [])?;
    tx.commit()?;
    Ok(())
}

#[cfg(not(feature = "inference"))]
pub(super) struct Scorer;
#[cfg(not(feature = "inference"))]
impl Scorer {
    pub fn new(_: Option<&Path>, _: bool, _: &str) -> Result<Self> {
        anyhow::bail!("This build supports keyword search only")
    }
    pub fn cached(&self, _: &Candidate) -> Option<f32> {
        None
    }
    pub fn fill(&mut self, _: &mut [Candidate]) -> Result<usize> {
        Ok(0)
    }
}

#[cfg(feature = "inference")]
pub(super) use enabled::Scorer;

#[cfg(feature = "inference")]
mod enabled {
    use super::*;
    use crate::{
        library::digest,
        semantic::{BUNDLED, MODEL_SHA256},
    };
    use anyhow::Context;
    use meme::{
        Embedder, Environment,
        llm::llamacpp::{EmbeddingMode, LlamaEmbedder},
    };
    use rusqlite::{OptionalExtension, params};
    use std::{
        collections::{HashMap, VecDeque},
        io::Write,
        sync::{Mutex, MutexGuard, OnceLock},
        time::Instant,
    };

    const DIM: usize = 384;
    const MAX_MEMORY: usize = 4096;
    #[derive(Default)]
    struct Memory {
        keys: VecDeque<String>,
        data: HashMap<String, Vec<f32>>,
    }
    impl Memory {
        fn insert(&mut self, key: String, vector: Vec<f32>) {
            if self.data.contains_key(&key) {
                return;
            }
            if self.keys.len() >= MAX_MEMORY
                && let Some(drop) = self.keys.pop_front()
            {
                self.data.remove(&drop);
            }
            self.keys.push_back(key.clone());
            self.data.insert(key, vector);
        }
    }

    fn model() -> Result<LlamaEmbedder> {
        static VERIFIED: OnceLock<bool> = OnceLock::new();
        ensure!(
            *VERIFIED.get_or_init(|| digest(BUNDLED) == MODEL_SHA256),
            "Bundled model verification failed"
        );
        // Even a read-only MCP session can perform inference without
        // materializing anything under the library, journal or checkout.
        #[cfg(target_os = "linux")]
        let (mut file, path) = {
            use rustix::fs::{MemfdFlags, memfd_create};
            use std::os::fd::AsRawFd;
            let file = std::fs::File::from(memfd_create("trusticanum-bge", MemfdFlags::CLOEXEC)?);
            let path = std::path::PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()));
            (file, path)
        };
        #[cfg(not(target_os = "linux"))]
        let (mut file, path) = {
            let f = tempfile::NamedTempFile::new()?;
            let path = f.path().to_owned();
            (f, path)
        };
        file.write_all(BUNDLED)?;
        file.flush()?;
        let mut env = Environment::default();
        env.meme_force_cpu = Some("1".into());
        env.meme_embed_context_size = Some("480".into());
        env.meme_embed_parallelism = Some(
            std::thread::available_parallelism()
                .map_or(1, |n| (n.get() / 4).clamp(1, 4))
                .to_string(),
        );
        LlamaEmbedder::new(&path, MODEL_SHA256, &env, EmbeddingMode::FullSequence)
            .context("Could not start the bundled embedding model")
    }

    fn unit(mut vector: Vec<f32>) -> Result<Vec<f32>> {
        ensure!(vector.len() == DIM, "Unexpected embedding dimensions");
        let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        ensure!(norm.is_finite() && norm > 0.0, "Invalid embedding");
        for x in &mut vector {
            *x /= norm;
        }
        Ok(vector)
    }

    fn load(db: &Connection, key: &str) -> Result<Option<Vec<f32>>> {
        let data: Option<(Vec<u8>, String)> = db
            .prepare_cached("SELECT vector,checksum FROM embeddings WHERE hash=?1 AND length(vector)=1536 AND length(checksum)=64")?
            .query_row([key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((bytes, checksum)) = data else {
            return Ok(None);
        };
        if bytes.len() != DIM * 4 || digest(&bytes) != checksum {
            return Ok(None);
        }
        let raw = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(f32::from_le_bytes)
            .collect();
        Ok(unit(raw).ok())
    }

    // Content addressing makes a stale cache incapable of reintroducing a
    // deleted source. Keep a rolling window of at most 65,536 derived vectors.
    fn save(db: &mut Connection, generation: i32, batch: &[(String, Vec<f32>)]) -> Result<()> {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if tx.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))? != generation {
            return Ok(());
        }
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO embeddings(hash,vector,checksum) VALUES(?1,?2,?3)",
            )?;
            for (key, vector) in batch {
                let bytes: Vec<_> = vector.iter().flat_map(|x| x.to_le_bytes()).collect();
                stmt.execute(params![key, bytes, digest(&bytes)])?;
            }
        }
        tx.execute(
            "DELETE FROM embeddings WHERE rowid <= (SELECT max(rowid) FROM embeddings)-65536",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(in crate::recall) struct Scorer {
        model: LlamaEmbedder,
        query: Vec<f32>,
        memory: MutexGuard<'static, Memory>,
        db: Option<(Connection, i32)>,
        write: bool,
    }

    fn key(row: &Candidate) -> String {
        digest(format!("{MODEL_SHA256}\0{}", row.input).as_bytes())
    }

    impl Scorer {
        pub fn new(root: Option<&Path>, write: bool, query: &str) -> Result<Self> {
            static MEMORY: OnceLock<Mutex<Memory>> = OnceLock::new();
            let memory = MEMORY
                .get_or_init(Default::default)
                .try_lock()
                .map_err(|_| anyhow::anyhow!("The local embedding engine is busy"))?;
            let db = root.and_then(|path| {
                let db = open(path, write).ok()?;
                let generation = db.query_row("PRAGMA user_version", [], |r| r.get(0)).ok()?;
                Some((db, generation))
            });
            let model = model()?;
            let q = format!("Represent this sentence for searching relevant passages: {query}");
            let query = unit(model.embed(&[&q])?.pop().context("No query vector")?)?;
            Ok(Self {
                model,
                query,
                memory,
                db,
                write,
            })
        }

        fn similarity(&self, v: &[f32]) -> f32 {
            v.iter().zip(&self.query).map(|(x, y)| x * y).sum()
        }

        pub fn cached(&self, row: &Candidate) -> Option<f32> {
            let key = key(row);
            if let Some((db, _)) = &self.db {
                if let Ok(Some(v)) = load(db, &key) {
                    return Some(self.similarity(&v));
                }
                // A writable run should also persist vectors previously seen
                // only in the read-only process memo.
                if self.write {
                    return None;
                }
            }
            self.memory.data.get(&key).map(|v| self.similarity(v))
        }

        pub fn fill(&mut self, rows: &mut [Candidate]) -> Result<usize> {
            // Ranking has already bounded these missing vectors. Batch
            // identical text once, but score each independently scoped hit.
            let mut positions = HashMap::new();
            let mut pending: Vec<(String, Vec<usize>)> = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                if row.similarity.is_some() {
                    continue;
                }
                let digest = key(row);
                let j = *positions.entry(digest.clone()).or_insert_with(|| {
                    pending.push((digest, Vec::new()));
                    pending.len() - 1
                });
                pending[j].1.push(i);
            }
            let started = Instant::now();
            let mut added = 0;
            for group in pending.chunks(16) {
                if started.elapsed() > Duration::from_secs(12) {
                    break;
                }
                let inputs: Vec<_> = group
                    .iter()
                    .map(|(_, ids)| rows[ids[0]].input.as_str())
                    .collect();
                let embeddings = self.model.embed(&inputs)?;
                ensure!(embeddings.len() == group.len(), "Incomplete vector batch");
                let mut batch = Vec::new();
                for ((key, ids), v) in group.iter().zip(embeddings) {
                    let v = unit(v)?;
                    let score = self.similarity(&v);
                    for i in ids {
                        rows[*i].similarity = Some(score);
                        added += rows[*i].hit.occurrences;
                    }
                    batch.push((key.clone(), v));
                }
                if self.write
                    && let Some((db, generation)) = &mut self.db
                    && save(db, *generation, &batch).is_ok()
                {
                    continue;
                }
                // A missing/unwritable cache never prevents reading canonical data.
                for (key, vector) in batch {
                    self.memory.insert(key, vector);
                }
            }
            Ok(added)
        }
    }
}
