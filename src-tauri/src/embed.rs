//! Local text embeddings, for recalling memories by meaning (#129).
//!
//! The model is potion-base-8M (Model2Vec, MIT): a static embedding table distilled from
//! bge-base-en-v1.5. A text's vector is the mean of its WordPiece tokens' rows, normalized, so it
//! needs no inference runtime and takes microseconds on any CPU. It is downloaded once (30 MB, at
//! a pinned revision, checked by SHA-256) into the data folder; from then on it works offline and
//! memories never leave the machine. Until it is there, recall uses keywords only.
//!
//! A namespace can pick a provider's embedding model instead (Settings → Memory recall model): its
//! `/embeddings` endpoint, called through the gateway with the namespace's key ([`Embedder`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use sha2::{Digest, Sha256};

use crate::error::{KalypsoError, Result};
use crate::store::Db;

/// Recorded with every vector, so vectors from different models are never compared.
pub const MODEL: &str = "potion-base-8M";
const REVISION: &str = "bf8b056651a2c21b8d2565580b8569da283cab23";
const FILES: [(&str, &str); 2] = [
    ("model.safetensors", "f65d0f325faadc1e121c319e2faa41170d3fa07d8c89abd48ca5358d9a223de2"),
    ("tokenizer.json", "e67e803f624fb4d67dea1c730d06e1067e1b14d830e2c2202569e3ef0f70bb50"),
];

pub struct Model {
    vocab: HashMap<String, u32>,
    dims: usize,
    table: Vec<f32>,
}

fn bad(what: &str) -> KalypsoError {
    KalypsoError::Invalid(format!("embedding model: {what}"))
}

impl Model {
    /// Read the model from `dir`: the WordPiece vocabulary from tokenizer.json and the
    /// `embeddings` table (F32, one row per token) from model.safetensors.
    pub fn load(dir: &Path) -> Result<Model> {
        let tok: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("tokenizer.json"))?).map_err(|_| bad("bad tokenizer"))?;
        let vocab: HashMap<String, u32> = tok["model"]["vocab"]
            .as_object()
            .ok_or_else(|| bad("no vocabulary"))?
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), u32::try_from(v.as_u64()?).ok()?)))
            .collect();
        let bytes = std::fs::read(dir.join("model.safetensors"))?;
        let n = bytes.get(..8).map(|b| u64::from_le_bytes(b.try_into().unwrap()) as usize).ok_or_else(|| bad("truncated"))?;
        let header: serde_json::Value = serde_json::from_slice(bytes.get(8..8usize.saturating_add(n)).ok_or_else(|| bad("truncated"))?)
            .map_err(|_| bad("bad header"))?;
        let e = &header["embeddings"];
        let num = |v: &serde_json::Value| v.as_u64().map(|x| x as usize);
        let (Some(rows), Some(dims), Some(from), Some(to)) =
            (num(&e["shape"][0]), num(&e["shape"][1]), num(&e["data_offsets"][0]), num(&e["data_offsets"][1]))
        else {
            return Err(bad("no embeddings table"));
        };
        let data = bytes.get(8 + n + from..8 + n + to).ok_or_else(|| bad("truncated"))?;
        if e["dtype"] != "F32" || dims == 0 || data.len() != rows * dims * 4 || vocab.values().any(|&id| id as usize >= rows) {
            return Err(bad("unexpected embeddings table"));
        }
        let table = data.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Ok(Model { vocab, dims, table })
    }

    /// The text's unit vector, or None when no word of it is in the vocabulary.
    pub fn embed(&self, text: &str) -> Option<Vec<f32>> {
        let mut sum = vec![0f32; self.dims];
        let mut n = 0;
        for id in self.tokens(text) {
            let row = &self.table[id as usize * self.dims..(id as usize + 1) * self.dims];
            sum.iter_mut().zip(row).for_each(|(s, x)| *s += x);
            n += 1;
        }
        let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
        if n == 0 || norm == 0.0 {
            return None;
        }
        Some(sum.into_iter().map(|x| x / norm).collect())
    }

    /// BERT tokenizing, as the model was trained with: lowercase, split on whitespace and
    /// punctuation, then greedy longest-match WordPiece. Unknown words are dropped (Model2Vec
    /// drops [UNK] too).
    // shortcut: accents aren't stripped ("café" doesn't match "cafe"), add NFD if non-English recall matters.
    fn tokens(&self, text: &str) -> Vec<u32> {
        let mut words: Vec<String> = Vec::new();
        let mut cur = String::new();
        for c in text.to_lowercase().chars() {
            let cjk = matches!(c as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF);
            if c.is_whitespace() || c.is_control() || c.is_ascii_punctuation() || cjk || !(c.is_alphanumeric() || c.is_ascii()) {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
                if !(c.is_whitespace() || c.is_control()) {
                    words.push(c.to_string());
                }
            } else {
                cur.push(c);
            }
        }
        words.extend((!cur.is_empty()).then_some(cur));
        let mut out = Vec::new();
        'word: for w in words.iter().filter(|w| w.chars().count() <= 100) {
            let mut pieces = Vec::new();
            let mut start = 0;
            while start < w.len() {
                let mut end = w.len();
                loop {
                    if end == start {
                        continue 'word;
                    }
                    let piece = if start == 0 { w[..end].to_string() } else { format!("##{}", &w[start..end]) };
                    if let Some(&id) = self.vocab.get(&piece) {
                        pieces.push(id);
                        break;
                    }
                    end -= 1;
                    while !w.is_char_boundary(end) {
                        end -= 1;
                    }
                }
                start = end;
            }
            out.extend(pieces);
        }
        out
    }
}

pub fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Cosine similarity of a unit query vector and a stored unit vector (0 when the sizes differ).
pub fn cosine(q: &[f32], blob: &[u8]) -> f32 {
    if blob.len() != q.len() * 4 {
        return 0.0;
    }
    blob.as_chunks::<4>().0.iter().zip(q).map(|(c, x)| f32::from_le_bytes(*c) * x).sum()
}

/// What makes a namespace's vectors: the local model, or a provider's (`provider/model`).
pub enum Embedder {
    Local(Arc<Model>),
    Provider { gw: Arc<crate::gateway::Gateway>, ns: String, provider: String, model: String },
}

impl Embedder {
    /// Recorded with each vector: vectors from another model are made again, never compared.
    pub fn name(&self) -> String {
        match self {
            Embedder::Local(_) => MODEL.into(),
            Embedder::Provider { provider, model, .. } => format!("{provider}/{model}"),
        }
    }

    /// Each text's unit vector (None when it has nothing to embed).
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Option<Vec<f32>>>> {
        match self {
            Embedder::Local(m) => Ok(texts.iter().map(|t| m.embed(t)).collect()),
            // Memory calls are synchronous: the request runs on its own thread and runtime, so it
            // works from any caller, inside the async runtime or not.
            Embedder::Provider { gw, ns, provider, model } => std::thread::scope(|s| {
                s.spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?
                        .block_on(crate::gateway::embeddings::embeddings(gw, ns, provider, model, texts))
                })
                .join()
                .unwrap_or_else(|_| Err(bad("the embedding request failed")))
            }),
        }
    }
}

// shortcut: memory functions take only the store, so the gateway that serves it is found here; pass it in if memory goes async.
static GATEWAYS: Mutex<Vec<Weak<crate::gateway::Gateway>>> = Mutex::new(Vec::new());

/// Called by every new gateway, so provider embeddings can go through it.
pub fn register(gw: &Arc<crate::gateway::Gateway>) {
    let mut all = GATEWAYS.lock().unwrap_or_else(|e| e.into_inner());
    all.retain(|g| g.strong_count() > 0);
    all.push(Arc::downgrade(gw));
}

/// What embeds memories in `ns`: its chosen provider model, or else the local model once it is
/// downloaded. None means keywords only.
pub fn for_ns(db: &Db, ns: &str) -> Option<Embedder> {
    let choice = crate::prompts::chat_settings(db, ns).map(|s| s.embeddings).unwrap_or_default();
    let Some((provider, model)) = choice.split_once('/') else { return local(db).map(Embedder::Local) };
    let gw = GATEWAYS.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).find(|g| std::ptr::eq(&*g.db, db))?;
    Some(Embedder::Provider { gw, ns: ns.into(), provider: provider.into(), model: model.into() })
}

static LOADED: Mutex<Option<(PathBuf, Arc<Model>)>> = Mutex::new(None);
static FETCHING: AtomicBool = AtomicBool::new(false);

/// Where a store keeps the model: `models/` next to the database.
pub fn dir_for(db: &Db) -> Option<PathBuf> {
    Some(db.path()?.parent()?.join("models").join(MODEL))
}

/// The local model for this store, once it's on disk. The first ask without it starts the
/// download in the background and returns None (recall falls back to keywords meanwhile).
pub fn local(db: &Db) -> Option<Arc<Model>> {
    let dir = dir_for(db)?;
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((d, m)) = loaded.as_ref() {
        if *d == dir {
            return Some(m.clone());
        }
    }
    if FILES.iter().all(|(f, _)| dir.join(f).is_file()) {
        match Model::load(&dir) {
            Ok(m) => {
                let m = Arc::new(m);
                *loaded = Some((dir, m.clone()));
                return Some(m);
            }
            Err(e) => {
                // Only checked files get here, so this is damage on disk: fetch them again.
                tracing::warn!(error = %e, "embedding model unreadable; downloading it again");
                FILES.iter().for_each(|(f, _)| drop(std::fs::remove_file(dir.join(f))));
            }
        }
    }
    // Unit tests never reach the network.
    if !cfg!(test) && !FETCHING.swap(true, Ordering::SeqCst) {
        tauri::async_runtime::spawn(async move {
            match fetch(&dir).await {
                Ok(()) => tracing::info!(model = MODEL, "embedding model ready; memories are now recalled by meaning too"),
                Err(e) => tracing::warn!(error = %e, "embedding model download failed; recall uses keywords until it succeeds"),
            }
            FETCHING.store(false, Ordering::SeqCst);
        });
    }
    None
}

/// Download the model files, each checked against its pinned SHA-256 before it is kept.
async fn fetch(dir: &Path) -> Result<()> {
    tokio::fs::create_dir_all(dir).await?;
    let net = |e: reqwest::Error| KalypsoError::Invalid(format!("embedding model download: {e}"));
    // A stalled connection must fail, or FETCHING stays set and no download is tried again until restart.
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .read_timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(net)?;
    for (name, sha) in FILES {
        let path = dir.join(name);
        if path.is_file() {
            continue;
        }
        let url = format!("https://huggingface.co/minishlab/{MODEL}/resolve/{REVISION}/{name}");
        let bytes = http.get(&url).send().await.map_err(net)?.error_for_status().map_err(net)?.bytes().await.map_err(net)?;
        if crate::vault::to_hex(&Sha256::digest(&bytes)) != sha {
            return Err(bad(&format!("{name} doesn't match its checksum")));
        }
        let part = dir.join(format!("{name}.part"));
        tokio::fs::write(&part, &bytes).await?;
        tokio::fs::rename(&part, &path).await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tiny model on disk in the real file formats: each word's row puts it on one axis of
    /// meaning, so "deploy" and "release" point the same way and share no letters.
    pub(crate) fn write_tiny_model(dir: &Path) {
        let words: [(&str, [f32; 3]); 8] = [
            ("deploy", [1.0, 0.0, 0.0]),
            ("release", [0.9, 0.1, 0.0]),
            ("##s", [0.0, 0.0, 0.1]),
            ("ship", [0.8, 0.0, 0.2]),
            ("database", [0.0, 1.0, 0.0]),
            ("postgres", [0.1, 0.9, 0.0]),
            ("lunch", [0.0, 0.0, 1.0]),
            ("[UNK]", [0.0, 0.0, 0.0]),
        ];
        std::fs::create_dir_all(dir).unwrap();
        let vocab: serde_json::Map<String, serde_json::Value> =
            words.iter().enumerate().map(|(i, (w, _))| (w.to_string(), i.into())).collect();
        std::fs::write(dir.join("tokenizer.json"), serde_json::json!({ "model": { "vocab": vocab } }).to_string()).unwrap();
        let data: Vec<u8> = words.iter().flat_map(|(_, v)| to_blob(v)).collect();
        let header =
            serde_json::json!({ "embeddings": { "dtype": "F32", "shape": [words.len(), 3], "data_offsets": [0, data.len()] } }).to_string();
        let mut file = (header.len() as u64).to_le_bytes().to_vec();
        file.extend(header.as_bytes());
        file.extend(data);
        std::fs::write(dir.join("model.safetensors"), file).unwrap();
    }

    #[test]
    fn words_close_in_meaning_get_close_vectors() {
        let tmp = tempfile::tempdir().unwrap();
        write_tiny_model(tmp.path());
        let m = Model::load(tmp.path()).unwrap();
        assert_eq!(m.tokens("Releases, deploy!"), vec![1, 2, 0], "wordpiece splits releases into release ##s; punctuation drops");
        assert!(m.tokens("zzz").is_empty());
        let q = m.embed("how do we deploy").unwrap();
        let near = cosine(&q, &to_blob(&m.embed("Releases ship on Fridays").unwrap()));
        let far = cosine(&q, &to_blob(&m.embed("Postgres is the database").unwrap()));
        assert!(near > 0.9 && far < 0.2, "{near} {far}");
        assert!(m.embed("nothing known here").is_none());
        assert_eq!(cosine(&q, &[0u8; 4]), 0.0, "vectors of another size never match");
    }

    #[test]
    fn a_damaged_model_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        write_tiny_model(tmp.path());
        let p = tmp.path().join("model.safetensors");
        let mut b = std::fs::read(&p).unwrap();
        b.truncate(b.len() - 4);
        std::fs::write(&p, b).unwrap();
        assert!(Model::load(tmp.path()).is_err());
    }
}
