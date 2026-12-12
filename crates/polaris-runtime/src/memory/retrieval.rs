//! Candidate discovery is transient. Reusable evidence is keyed by immutable
//! source identity in acquisition, not by an entire scored corpus per query.
use super::{query_words, MemoryService};
use crate::store::Result;
use polaris_core::{EmbeddingSettings, MemoryPurpose, MemoryRecord};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Default)]
pub(super) struct Match {
    pub lexical: f32,
    pub semantic: f32,
    pub start: usize,
    pub end: usize,
    pub matched: Vec<usize>,
    pub entrance: f32,
    title_terms: Vec<usize>,
    global: bool,
    named_topic: bool,
    indexed: bool,
}

type Scores = HashMap<String, Match>;
pub(super) type Vectors = HashMap<String, Vec<f32>>;

// Match complete Latin tokens in unsolicited results. In particular a short
// field name in source code must not match the middle of an unrelated word.
fn contains_term(text: &str, word: &str) -> bool {
    if !word.is_ascii() {
        return text.contains(word);
    }
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(start, _)| {
        (start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
            && !bytes.get(start + word.len()).is_some_and(u8::is_ascii_alphanumeric)
    })
}

fn search_text(record: &MemoryRecord, words: &[String], explicit: bool) -> Match {
    let hit = |text: &str, word: &str| if explicit { text.contains(word) } else { contains_term(text, word) };
    let coverage = |text: &str| {
        words.iter().filter(|word| hit(text, word)).count() as f32 / words.len().max(1) as f32
    };
    let heading = record.title.to_lowercase();
    let title = coverage(&heading);
    let entrance = record.paths.iter().filter(|p| !p.disclosure.is_empty() &&
        coverage(&p.disclosure.to_lowercase()) > 0.2)
        .map(|p| p.priority.clamp(0, 100) as f32 / 100.0).fold(0.0, f32::max);
    let mut best = Match { entrance, ..Default::default() };
    // A reviewed decision/lesson is one knowledge unit with its qualifications.
    // For imported material choose an actual paragraph or sentence.
    let intact = matches!(record.purpose, Some(MemoryPurpose::UserPreference |
        MemoryPurpose::DesignDecision | MemoryPurpose::CausalLesson));
    let mut offset = 0;
    let mut prior = None;
    let mut cuts = Vec::new();
    if !intact {
        for (i, c) in record.content.char_indices() {
            if let Some(p) = prior {
                let script_boundary = char::is_alphanumeric(p) && c.is_alphanumeric()
                    && char::is_ascii(&p) != c.is_ascii();
                let sentence_end = matches!(p,'\n'|'。'|'！'|'？'|'!'|'?') ||
                    (p == '.' && !c.is_alphanumeric()) || (p == '.' && !c.is_ascii());
                if script_boundary || sentence_end { cuts.push(i); }
            }
            prior=Some(c);
        }
    }
    cuts.push(record.content.len());
    let mut byte_start = 0;
    for stop in cuts {
        let part=&record.content[byte_start..stop];
        let end=offset + part.chars().count();
        let score=coverage(&part.to_lowercase());
        if best.end == 0 || score>best.lexical { best.start=offset;best.end=end;best.lexical=score; }
        offset=end;byte_start=stop;
    }
    best.title_terms = words.iter().enumerate().filter(|(_, w)| hit(&heading, w)).map(|(i, _)| i).collect();
    best.global = record.scope == "global";
    if best.global && !explicit {
        // A named subject at the start of a title or a distinctive identifier
        // (including acronyms) is useful even inside a long mixed-language goal.
        best.named_topic = record.title.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|s| !s.is_empty()).any(|name| {
                name.len() >= 3 && (record.title.starts_with(name)
                    || name.bytes().skip(1).any(|b| b.is_ascii_uppercase()))
                    && name.bytes().any(|b| b.is_ascii_alphabetic())
                    && words.binary_search(&name.to_ascii_lowercase()).is_ok()
            });
    }
    best.lexical = title.max(best.lexical);
    let evidence = format!("{} {}",record.title,passage(&record.content,best.start,best.end)).to_lowercase();
    best.matched = words.iter().enumerate().filter(|(_,w)| hit(&evidence, w)).map(|(i,_)| i).collect();
    best
}

impl MemoryService {
    /// Score eligible source records for unmet needs. Vector reads are keyed to
    /// this candidate set; a failed plugin yields lexical discovery immediately.
    pub(super) async fn search_queries(
        &self, settings: &EmbeddingSettings, records: &[MemoryRecord], texts: &[String], explicit: bool,
    ) -> Result<(Vec<Scores>, u32, bool, Vectors)> {
        let mut docs = Vectors::new();
        let mut billed = 0;
        let mut encoded = Vec::new();
        let mut complete = true;
        if !texts.is_empty() && !records.is_empty() && self.embeddings.available(settings) {
            let space = self.embeddings.key(settings);
            let ids = serde_json::to_string(&records.iter().map(|r| &r.id).collect::<Vec<_>>())?;
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT memory_id,vector FROM memory_vectors WHERE model_key=? AND memory_id IN (SELECT value FROM json_each(?))")
                .bind(&space).bind(ids).fetch_all(&self.store.pool).await?;
            if !rows.is_empty() {
                match self.embeddings.embed_billed(settings, texts.to_vec(), true).await {
                    Ok((queries, tokens)) if self.embeddings.key(settings) == space => {
                        encoded = queries;
                        billed = tokens;
                        for (id, bytes) in rows {
                            let data = docs.entry(id).or_insert_with(|| vec![0.; bytes.len()/4]);
                            if data.len() * 4 == bytes.len() {
                                for (target, value) in data.iter_mut().zip(bytes.as_chunks::<4>().0) {
                                    *target += f32::from_le_bytes(*value);
                                }
                            }
                        }
                    }
                    _ => complete = false,
                }
            }
        }
        let mut results = Vec::with_capacity(texts.len());
        for (i, query) in texts.iter().enumerate() {
            let words = query_words(query);
            let mut found = HashMap::new();
            for r in records {
                let mut m = search_text(r, &words, explicit);
                if let Some(value) = encoded.get(i).zip(docs.get(&r.id)).and_then(|(q,v)| super::cosine(q,v)) {
                    m.semantic = value; m.indexed = true;
                }
                found.insert(r.id.clone(), m);
            }
            results.push(found);
        }
        Ok((results, billed, complete, docs))
    }
}

pub(super) fn navigation_path(record: &MemoryRecord) -> Option<&str> {
    if record.purpose != Some(MemoryPurpose::SourceNavigation) {
        return None;
    }
    let locator = record.source_locator.as_deref()?;
    let path = locator.split_once('#').map_or(locator, |(path, _)| path);
    Some(path.strip_prefix("./").unwrap_or(path))
}

pub(super) fn covered_source(record: &MemoryRecord, files: &BTreeSet<String>, sources: &BTreeSet<String>) -> bool {
    let same_source = record.purpose == Some(MemoryPurpose::SourceNavigation)
        && !record.source_ids.is_empty() && record.source_ids.iter().all(|s| sources.contains(s));
    same_source || navigation_path(record).is_some_and(|path| files.contains(path))
}

/// Semantic duplicate suppression requires shared provenance and purpose. A
/// different number/condition or a different cause in one source is retained.
pub(super) fn same_claim(a: &MemoryRecord, b: &MemoryRecord, vectors: &Vectors) -> bool {
    if a.purpose != b.purpose || a.status != b.status || a.valid_from != b.valid_from ||
        a.valid_until != b.valid_until || !a.source_ids.iter().any(|s| b.source_ids.contains(s)) { return false; }
    let words = |s: &str| -> BTreeSet<String> { query_words(s).into_iter().collect() };
    let aw = words(&a.content);
    let bw = words(&b.content);
    if aw.is_empty() || bw.is_empty() { return false; }
    let qualifiers = |s: &str| -> Vec<String> {
        let text=s.to_lowercase();
        let mut keys:Vec<_> = text.split(|c:char| !c.is_alphanumeric()).filter(|w| w.chars().any(char::is_numeric))
            .map(str::to_owned).collect();
        for q in ["not", "never", "unless", "except", "without", "only", "不能", "不应", "仅", "除非", "禁止"] {
            if text.contains(q) { keys.push(q.to_owned()); }
        }
        keys.sort(); keys.dedup(); keys
    };
    if qualifiers(&a.content) != qualifiers(&b.content) {return false;}
    let overlap=aw.intersection(&bw).count() as f32 / aw.union(&bw).count() as f32;
    let semantic=vectors.get(&a.id).zip(vectors.get(&b.id)).and_then(|(x,y)|super::cosine(x,y));
    overlap >= 0.9 || (overlap >= 0.35 && semantic.is_some_and(|v| v >= 0.97))
}

/// Stop a preview at a lexical boundary. Exact reads may address any Unicode
/// offset, including in a long path or identifier.
pub(super) fn preview_end(chars: &[char], room: usize) -> usize {
    if room >= chars.len() { return chars.len(); }
    (1..=room).rev().find(|&end| {
        let (c, next)=(chars[end-1],chars[end]);
        !c.is_ascii_alphanumeric() || !next.is_ascii_alphanumeric()
    }).unwrap_or(0)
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
    explicit: bool,
) {
    let words = query_words(query);
    if words.is_empty() || scores.is_empty() {
        return;
    }
    let mut df = vec![0usize; words.len()];
    let mut cosines = Vec::new();
    for found in scores.values() {
        for &i in &found.matched {
            df[i] += 1;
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
    let population = scores.len() as f32;
    let information = (population + 1.0).ln();
    let weights: Vec<_> = df.iter().map(|&frequency|
        ((population + 1.0) / (frequency as f32 + 0.5)).ln().max(0.0)).collect();
    // A matched fragment must represent the information requested. Summing
    // raw IDF alone rewards a long assignment for incidental words scattered
    // through unrelated historical sources. Absent terms cannot identify
    // one source over another, so compare each hit to the attainable mass.
    let attainable: f32 = weights.iter().zip(&df).filter(|(_, n)| **n > 0).map(|(w, _)| w).sum();
    for found in scores.values_mut() {
        let count = found.matched.len();
        let mass: f32 = found.matched.iter().map(|&i| weights[i]).sum();
        let topic_anchor = found.title_terms.iter().any(|&i| {
            let word = &words[i];
            let identifiable = if word.is_ascii() { word.len() >= 4 } else { word.chars().count() >= 3 };
            identifiable && weights[i] > information * 0.5
        });
        let full_match = count == words.len();
        let salient_short_query = count * 3 >= words.len()
            && found
                .matched
                .iter()
                .any(|i| words[*i].chars().count() >= 3);
        // A lone incidental word in a long request is common. A complete
        // short query or several terms identifying a small part of this corpus
        // can justify unsolicited memory. Explicit search can be broader.
        let unusual = found.semantic > q3 + 1.5 * (q3 - q1) && cosines.len() >= 4;
        // Across workspaces require evidence of the decision's topic. Sparse
        // coincidence in a long body cannot establish that its conditions apply.
        let shared_topic = found.title_terms.iter().filter(|&&i| {
            let word = &words[i];
            if word.is_ascii() { word.len() >= 4 && word.bytes().any(|b| b.is_ascii_alphabetic()) }
            else { word.chars().count() >= 3 }
        }).take(2).count() == 2;
        let named = found.global && found.named_topic;
        let relevant = !found.global || explicit || named || shared_topic || unusual
            || (full_match && topic_anchor);
        let grounded = relevant && count > 0
            && (named || full_match
                || salient_short_query
                || (count >= 2 && mass >= information * 0.5
                    && (explicit || topic_anchor || mass >= attainable * 0.5))
                || (explicit && mass >= information * 0.5));
        found.lexical = if grounded {
            let specificity = mass / (mass + information);
            specificity.max(if full_match { 1.0 } else { 0.0 })
        } else {
            0.0
        };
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
