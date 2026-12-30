//! Provider embeddings for memory recall (#129): an OpenAI-compatible `/embeddings` call with
//! the namespace's own provider key, budget-checked and metered like every other model call, as
//! "memory". Used only when a namespace picks a provider model; the local model is the default.

use std::sync::Arc;
use std::time::Instant;

use super::{unpriced, Call, Format, Gateway, Meter};
use crate::error::{KalypsoError, Result};
use crate::providers::{check_id, preset, secret_prefix};

pub const SOURCE: &str = "memory";
/// Texts per request: Gemini takes at most 100.
const BATCH: usize = 96;
/// Characters per request (about 8k tokens): Mistral takes about 16k tokens.
const BATCH_CHARS: usize = 32_000;

/// `texts` in requests of at most [`BATCH`] texts and [`BATCH_CHARS`] characters (a longer text
/// goes alone). A caller that stores each batch's vectors keeps them when a later batch fails.
pub fn batches(texts: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut chars) = (0, 0);
    for (i, t) in texts.iter().enumerate() {
        if i > start && (i - start == BATCH || chars + t.len() > BATCH_CHARS) {
            out.push(&texts[start..i]);
            (start, chars) = (i, 0);
        }
        chars += t.len();
    }
    if start < texts.len() {
        out.push(&texts[start..]);
    }
    out
}

/// Each text's unit vector from `provider`'s `model`, in order (None for an empty one).
pub async fn embeddings(gw: &Arc<Gateway>, ns: &str, provider: &str, model: &str, texts: &[String]) -> Result<Vec<Option<Vec<f32>>>> {
    check_id(provider)?;
    let prefix = secret_prefix(provider);
    let base = gw
        .vault
        .lookup(&gw.db, ns, &format!("{prefix}_BASE_URL"))?
        .or_else(|| preset(provider).map(|p| p.base_url.to_string()))
        .ok_or_else(|| KalypsoError::Invalid(format!("the embedding provider {provider} isn't connected in {ns}")))?;
    let key = gw.vault.lookup(&gw.db, ns, &format!("{prefix}_API_KEY"))?;
    if let Some(why) = crate::budget::check(&gw.db, ns, "")?.block.or_else(|| unpriced(gw, ns, model)) {
        return Err(KalypsoError::Runtime(why));
    }
    let net = |e: reqwest::Error| KalypsoError::Invalid(format!("couldn't reach {provider} for embeddings: {}", e.without_url()));
    // Its own client: this runs on a runtime made for the call, and pooled connections die with it.
    let http = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(10)).timeout(std::time::Duration::from_secs(20));
    let http = http.build().map_err(net)?;
    let mut out = Vec::with_capacity(texts.len());
    for chunk in batches(texts) {
        let call = Call {
            gw: gw.clone(),
            key_id: String::new(),
            ns: ns.into(),
            source: SOURCE.into(),
            provider: provider.into(),
            model: model.into(),
            stream: false,
            started: Instant::now(),
            parts: [0, 0, chunk.iter().map(|t| t.len() as u64).sum(), 0],
        };
        let mut req =
            http.post(format!("{}/embeddings", base.trim_end_matches('/'))).json(&serde_json::json!({ "model": model, "input": chunk }));
        if let Some(k) = &key {
            req = req.bearer_auth(k);
        }
        let res = req.send().await.map_err(net)?;
        let status = res.status().as_u16();
        let body = res.bytes().await.map_err(net)?;
        let mut meter = Meter::new(Format::OpenAi, false);
        meter.feed(&body);
        let (usage, m) = meter.finish();
        call.finish(status, usage, m);
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        if !(200..300).contains(&status) {
            let reason = v["error"]["message"].as_str().or(v["error"].as_str()).unwrap_or("no reason given");
            return Err(KalypsoError::Invalid(format!("{provider} answered {status} for embeddings: {reason}")));
        }
        out.extend(vectors(&v, chunk.len())?);
    }
    Ok(out)
}

/// `{"data": [{"index": i, "embedding": [...]}]}` as unit vectors in input order.
fn vectors(v: &serde_json::Value, n: usize) -> Result<Vec<Option<Vec<f32>>>> {
    let mut out = vec![None; n];
    for (i, d) in v["data"].as_array().into_iter().flatten().enumerate() {
        let at = d["index"].as_u64().map_or(i, |x| x as usize);
        let e: Vec<f32> = d["embedding"].as_array().into_iter().flatten().filter_map(|x| x.as_f64()).map(|x| x as f32).collect();
        let norm = e.iter().map(|x| x * x).sum::<f32>().sqrt();
        if let (Some(slot), true) = (out.get_mut(at), norm > 0.0) {
            *slot = Some(e.into_iter().map(|x| x / norm).collect());
        }
    }
    if out.iter().all(Option::is_none) && n > 0 {
        return Err(KalypsoError::Invalid("the embedding provider sent no vectors".into()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_stay_under_count_and_size() {
        let n = |b: Vec<&[String]>| b.iter().map(|c| c.len()).collect::<Vec<_>>();
        assert!(batches(&[]).is_empty());
        assert_eq!(n(batches(&vec!["a".to_string(); 200])), [96, 96, 8]);
        let big = vec!["x".repeat(20_000); 3];
        assert_eq!(n(batches(&big)), [1, 1, 1]);
        let huge = vec!["x".repeat(40_000), "y".into()];
        assert_eq!(n(batches(&huge)), [1, 1], "a text over the size goes alone");
    }
}
