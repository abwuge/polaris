//! Reusable search work is a query/record-version pair. Role decisions, feedback,
//! text, prompt history and permission grants never enter the shared cache.
use super::{lexical_score, query_words, MemoryService};
use crate::store::Result;
use crate::util::hash;
use polaris_core::{EmbeddingSettings, MemoryRecord};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const PASSAGE_CHARS: usize = 600;
// Resource limits apply only to the reusable index. A larger query can still
// search and deliver results normally.
const CACHE_QUERIES: i64 = 64;
const MAX_CACHE_BYTES: usize = 256 * 1024;
const SEARCH_FORMAT: u32 = 3;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Match {
    pub lexical: f32,
    pub semantic: f32,
    pub start: usize,
    pub end: usize,
    matched: Vec<u16>,
    pub entrance: f32,
    version: u32,
    indexed: bool,
}

type Scores = HashMap<String, Match>;
impl crate::Store {
    async fn cached_search(&self, key: &str) -> Result<Scores> {
        let body: Option<String> =
            sqlx::query_scalar("SELECT result FROM memory_searches WHERE key=?")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?;
        Ok(body
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default())
    }

    async fn save_search(&self, key: &str, scores: &Scores) -> Result<()> {
        let encoded = serde_json::to_string(scores)?;
        if encoded.len() > MAX_CACHE_BYTES {
            return Ok(());
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("INSERT OR REPLACE INTO memory_searches(key,result) VALUES(?,?)")
            .bind(key)
            .bind(encoded)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "DELETE FROM memory_searches WHERE seq <=
            (SELECT seq FROM memory_searches ORDER BY seq DESC LIMIT 1 OFFSET ?)",
        )
        .bind(CACHE_QUERIES)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

fn search_text(record: &MemoryRecord, words: &[String]) -> Match {
    let title = lexical_score(words, &record.title.to_lowercase());
    let entrance = record
        .paths
        .iter()
        .filter(|p| {
            !p.disclosure.is_empty() && lexical_score(words, &p.disclosure.to_lowercase()) > 0.2
        })
        .map(|p| p.priority.clamp(0, 100) as f32 / 100.0)
        .fold(0.0, f32::max);
    let mut best = Match {
        version: record.version,
        entrance,
        ..Default::default()
    };
    if record.content.chars().take(PASSAGE_CHARS + 1).count() <= PASSAGE_CHARS {
        best.lexical = title.max(lexical_score(words, &record.content.to_lowercase()));
        best.end = record.content.chars().count();
        return best;
    }
    let mut offset = 0;
    let mut start = 0;
    let mut chars = 0;
    // Keep adjacent lines of one causal episode together. For a single long
    // paragraph the hard limit guarantees bounded lexical exposure and payload.
    for (i, c) in record.content.char_indices() {
        chars += 1;
        let end = i + c.len_utf8();
        if chars < PASSAGE_CHARS
            && end != record.content.len()
            && !(chars >= PASSAGE_CHARS / 2 && matches!(c, '\n' | '。' | '!' | '?' | '.'))
        {
            continue;
        }
        let score = lexical_score(words, &record.content[offset..end].to_lowercase());
        if best.end == 0 || score > best.lexical {
            best.lexical = score;
            best.start = start;
            best.end = start + chars;
        }
        start += chars;
        offset = end;
        chars = 0;
    }
    best.lexical = best.lexical.max(title);
    best
}

impl MemoryService {
    /// Each shared query contributes an independently reusable prefix. New role
    /// observations add another query and only changed record versions are scored.
    pub(super) async fn search_queries(
        &self,
        project: &str,
        settings: &EmbeddingSettings,
        records: &[MemoryRecord],
        texts: &[String],
    ) -> Result<(Vec<Scores>, u32, bool)> {
        if texts.is_empty() {
            return Ok((Vec::new(), 0, true));
        }
        let space = self.embeddings.key(settings);
        let available = self.embeddings.available(settings);
        let indexed: HashSet<String> = if available {
            sqlx::query_scalar("SELECT DISTINCT v.memory_id FROM memory_vectors v JOIN memory_records r ON r.id=v.memory_id WHERE v.model_key=? AND r.scope IN (?, 'global') AND r.status IN ('active','tentative','conflict')")
                .bind(&space).bind(project).fetch_all(&self.store.pool).await?.into_iter().collect()
        } else {
            HashSet::new()
        };
        let mut results = Vec::new();
        let mut keys = Vec::new();
        let mut missing = Vec::new();
        let mut queries_to_embed = Vec::new();
        let mut need_vectors = HashSet::new();
        for (index, text) in texts.iter().enumerate() {
            let key = hash(&serde_json::to_string(&(
                SEARCH_FORMAT,
                project,
                &space,
                text,
            ))?);
            let scores = self.store.cached_search(&key).await?;
            let changed: Vec<_> = records
                .iter()
                .filter(|r| {
                    matches!(r.status.as_str(), "active" | "tentative" | "conflict")
                        && !scores.get(&r.id).is_some_and(|s| {
                            s.version == r.version && s.indexed == indexed.contains(&r.id)
                        })
                })
                .collect();
            let needed: Vec<_> = changed
                .iter()
                .filter(|r| indexed.contains(&r.id))
                .map(|r| r.id.as_str())
                .collect();
            if !needed.is_empty() {
                queries_to_embed.push(index);
            }
            need_vectors.extend(needed);
            keys.push(key);
            results.push(scores);
            missing.push(changed);
        }
        let mut tokens = 0;
        let mut query_vectors = HashMap::new();
        let mut vectors: HashMap<String, Vec<Vec<f32>>> = HashMap::new();
        if !queries_to_embed.is_empty() {
            let inputs = queries_to_embed.iter().map(|i| texts[*i].clone()).collect();
            if let Ok(Ok((encoded, billed))) = tokio::time::timeout(
                std::time::Duration::from_millis(350),
                self.embeddings.embed_billed(settings, inputs, true),
            )
            .await
            {
                tokens = billed;
                if space == self.embeddings.key(settings) {
                    query_vectors.extend(queries_to_embed.into_iter().zip(encoded));
                    let rows: Vec<(String, Vec<u8>)> = sqlx::query_as("SELECT memory_id, vector FROM memory_vectors WHERE model_key=? AND memory_id IN (SELECT value FROM json_each(?))")
                        .bind(&space).bind(serde_json::to_string(&need_vectors)?).fetch_all(&self.store.pool).await?;
                    for (id, bytes) in rows {
                        vectors.entry(id).or_default().push(
                            bytes
                                .as_chunks::<4>()
                                .0
                                .iter()
                                .map(|b| f32::from_le_bytes(*b))
                                .collect(),
                        );
                    }
                }
            }
        }
        let current: HashSet<&str> = records
            .iter()
            .filter(|r| matches!(r.status.as_str(), "active" | "tentative" | "conflict"))
            .map(|r| r.id.as_str())
            .collect();
        let mut complete = true;
        for (i, changed) in missing.into_iter().enumerate() {
            if changed.is_empty() && results[i].len() == current.len() {
                continue;
            }
            let scores = &mut results[i];
            scores.retain(|id, _| current.contains(id.as_str()));
            let words = query_words(&texts[i]);
            for record in changed {
                let mut found = search_text(record, &words);
                let evidence = format!(
                    "{} {}",
                    record.title,
                    passage(&record.content, found.start, found.end)
                )
                .to_lowercase();
                found.matched = words
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| evidence.contains(w.as_str()))
                    .map(|(i, _)| i as u16)
                    .collect();
                if let Some((q, chunks)) = query_vectors.get(&i).zip(vectors.get(&record.id)) {
                    // One pair of votes per record. More chunks cannot win a
                    // best-of-N lottery for the vector-only part of the ranking.
                    let (sum, n) = chunks
                        .iter()
                        .filter_map(|v| super::cosine(q, v))
                        .fold((0.0, 0usize), |(s, n), v| (s + v, n + 1));
                    if n > 0 {
                        found.semantic = sum / n as f32;
                        found.indexed = true;
                    }
                }
                scores.insert(record.id.clone(), found);
            }
            if scores
                .iter()
                .any(|(id, found)| indexed.contains(id) && !found.indexed)
            {
                // Use lexical results now and retry the unavailable vector work
                // on the next request, including an unchanged role input.
                complete = false;
                continue;
            }
            if let Err(error) = self.store.save_search(&keys[i], scores).await {
                tracing::warn!(%error, "could not persist reusable memory search");
            }
        }
        Ok((results, tokens, complete))
    }
}

pub(super) fn passage(text: &str, start: usize, end: usize) -> String {
    text.chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect()
}

/// Suppress literal material already in the business request or another selected
/// projection. A design rationale absent from the source still gets through.
pub(super) fn covered(text: &str, context: &[&str]) -> bool {
    let text = text.trim();
    // A bare identifier may be the query itself, without conveying the fact.
    text.chars().count() >= 16 && context.iter().any(|part| part.contains(text))
}

/// Calibrate against this role's eligible corpus. Raw cosine from different
/// embedding spaces has no portable relevance threshold (e5 is often high
/// even for unrelated material). Lexical evidence also depends on how common
/// the matching terms are in this project. Keep these adjustments out of the
/// versioned search index so a changed distribution needs no re-embedding.
pub(super) fn calibrate(
    scores: &mut Scores,
    query: &str,
    eligible: &HashSet<&str>,
    explicit: bool,
) {
    let words = query_words(query);
    if words.is_empty() || eligible.is_empty() {
        return;
    }
    let mut df = vec![0usize; words.len()];
    let mut cosines = Vec::new();
    for (_, found) in scores
        .iter()
        .filter(|(id, _)| eligible.contains(id.as_str()))
    {
        for &i in &found.matched {
            df[usize::from(i)] += 1;
        }
        if found.indexed {
            cosines.push(found.semantic);
        }
    }
    cosines.sort_by(f32::total_cmp);
    let quantile = |n: usize| {
        cosines
            .get(cosines.len().saturating_sub(1) * n / 4)
            .copied()
            .unwrap_or_default()
    };
    let (q1, median, q3, highest) = (quantile(1), quantile(2), quantile(3), quantile(4));
    let population = eligible.len() as f32;
    let information = (population + 1.0).ln();
    for found in scores.values_mut() {
        let count = found.matched.len();
        let mass: f32 = found
            .matched
            .iter()
            .map(|&i| {
                ((population + 1.0) / (df[usize::from(i)] as f32 + 0.5))
                    .ln()
                    .max(0.0)
            })
            .sum();
        let full_match = count == words.len();
        let salient_short_query = count * 3 >= words.len()
            && found
                .matched
                .iter()
                .any(|i| words[usize::from(*i)].chars().count() >= 3);
        // A lone incidental word in a long request is common. A complete
        // short query or several terms identifying a small part of this corpus
        // can justify unsolicited memory. Explicit search can be broader.
        let grounded = count > 0
            && (full_match
                || salient_short_query
                || (count >= 2 && mass >= information * 0.5)
                || (explicit && mass >= information * 0.5));
        found.lexical = if grounded {
            let specificity = mass / (mass + information);
            specificity.max(if full_match { 1.0 } else { 0.0 })
        } else {
            0.0
        };
        let unusual = found.semantic > q3 + 1.5 * (q3 - q1) && cosines.len() >= 4;
        found.semantic = if found.indexed && highest > median && (grounded || explicit && unusual) {
            ((found.semantic - median) / (highest - median)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !grounded {
            found.entrance = 0.0;
        }
    }
}
