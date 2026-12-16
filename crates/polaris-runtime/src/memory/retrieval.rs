//! Candidate discovery is transient. Reusable evidence is keyed by immutable
//! source identity in acquisition, not by an entire scored corpus per query.
use super::{query_words, MemoryService};
use crate::store::Result;
use polaris_core::{EmbeddingSettings, MemoryPurpose, MemoryRecord};
use std::collections::{BTreeSet, HashMap};

// Include only ranking and duplicate policy in recall stamps and search
// cursors. Network timeouts and unrelated settings must leave them intact.
#[derive(serde::Serialize)]
pub(super) struct Policy {
    pub minimum: f32,
    pub semantic: f32,
    pub path: f32,
    path_match: f32,
    pub confidence: f32,
    pub link_minimum: f32,
    pub link_decay: f32,
    literal_chars: usize,
    duplicate: f32,
    shared: f32,
    similarity: f32,
    specificity: f32,
    coverage: f32,
    outlier: f32,
    words_per_hit: usize,
    term_chars: usize,
    ascii_title_chars: usize,
    supporting_terms: usize,
    semantic_samples: usize,
}

impl From<&polaris_core::RuntimeTuning> for Policy {
    fn from(t: &polaris_core::RuntimeTuning) -> Self {
        use super::percent as pct;
        Self {
            minimum: pct(t.recall_min_pct),
            semantic: pct(t.recall_semantic_pct),
            path: pct(t.recall_path_pct),
            path_match: pct(t.recall_path_match_pct),
            confidence: pct(t.recall_confidence_pct),
            link_minimum: pct(t.recall_link_min_pct),
            link_decay: pct(t.recall_link_decay_pct),
            literal_chars: t.recall_literal_chars as usize,
            duplicate: pct(t.recall_duplicate_pct),
            shared: pct(t.recall_shared_pct),
            similarity: pct(t.recall_similarity_pct),
            specificity: pct(t.recall_specificity_pct),
            coverage: pct(t.recall_coverage_pct),
            outlier: pct(t.recall_outlier_pct),
            words_per_hit: t.recall_words_per_hit as usize,
            term_chars: t.recall_term_chars as usize,
            ascii_title_chars: t.recall_ascii_title_chars as usize,
            supporting_terms: t.recall_supporting_terms as usize,
            semantic_samples: t.recall_semantic_samples as usize,
        }
    }
}

impl Policy {
    fn identifiable(&self, term: &str) -> bool {
        if term.is_ascii() {
            term.len() >= self.ascii_title_chars
        } else {
            term.chars().count() >= self.term_chars
        }
    }
}

#[derive(Default)]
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

type Scores = Vec<Match>;
pub(super) type Vectors = HashMap<String, Vec<f32>>;

pub(super) struct Query<'a> {
    pub source: &'a str,
    pub text: String,
    words: Vec<String>,
}

impl<'a> Query<'a> {
    pub fn new(source: &'a str, text: String) -> Self {
        Self {
            source,
            words: query_words(&text),
            text,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn matched<'b>(&'b self, m: &'b Match) -> impl Iterator<Item = &'b str> {
        m.matched.iter().map(|&i| self.words[i].as_str())
    }
}

// Reflection scores each distinct substring once, including embedded names
// and overlapping CJK n-grams. It does not use discovery's word boundaries.
pub(super) fn line_scorer(words: &[String], reuse_bytes: usize) -> impl FnMut(&str) -> usize + '_ {
    let reuse = words.iter().map(String::len).sum::<usize>() <= reuse_bytes;
    let mut matcher = Matcher::new(words, true, reuse);
    move |line| matcher.matches(line).iter().map(|&i| words[i].len()).sum()
}

// Match each passage in one pass, including overlapping CJK n-grams and
// embedded technical names. The scratch space only grows with the query.
struct Matcher<'a> {
    words: &'a [String],
    explicit: bool,
    patterns: Option<aho_corasick::AhoCorasick>,
    seen: Vec<bool>,
    hits: Vec<usize>,
}

impl<'a> Matcher<'a> {
    fn new(words: &'a [String], explicit: bool, reuse: bool) -> Self {
        // Only build an automaton when we can reuse it across records and
        // patterns. A single term or one record is cheaper to scan directly.
        let patterns = if reuse && words.len() > 1 {
            aho_corasick::AhoCorasick::builder()
                .kind(Some(aho_corasick::AhoCorasickKind::ContiguousNFA))
                .build(words)
                .ok()
        } else {
            None
        };
        Self {
            words,
            explicit,
            patterns,
            seen: vec![false; words.len()],
            hits: Vec::new(),
        }
    }

    fn matches(&mut self, text: &str) -> &[usize] {
        for i in self.hits.drain(..) {
            self.seen[i] = false;
        }
        let text = text.to_lowercase();
        let bytes = text.as_bytes();
        let accept = |word: &str, start: usize, end: usize| {
            self.explicit
                || !word.is_ascii()
                || ((start == 0 || !bytes[start - 1].is_ascii_alphanumeric())
                    && !bytes.get(end).is_some_and(u8::is_ascii_alphanumeric))
        };
        if let Some(patterns) = &self.patterns {
            for m in patterns.find_overlapping_iter(bytes) {
                let i = m.pattern().as_usize();
                if !self.seen[i] && accept(&self.words[i], m.start(), m.end()) {
                    self.hits.push(i);
                    self.seen[i] = true;
                    if self.hits.len() == self.words.len() {
                        break;
                    }
                }
            }
        } else {
            for (i, word) in self.words.iter().enumerate() {
                if word.len() <= text.len()
                    && text
                        .match_indices(word)
                        .any(|(start, _)| accept(word, start, start + word.len()))
                {
                    self.hits.push(i);
                }
            }
        }
        &self.hits
    }

    fn search(&mut self, record: &MemoryRecord, policy: &Policy) -> Match {
        let total = self.words.len().max(1) as f32;
        let title_terms = self.matches(&record.title).to_vec();
        let entrance = record
            .paths
            .iter()
            .filter(|p| {
                policy.path > 0.0 && !p.disclosure.is_empty()
                    && self.matches(&p.disclosure).len() as f32 / total > policy.path_match
            })
            .map(|p| p.priority.clamp(0, 100) as f32 / 100.0)
            .fold(0.0, f32::max);
        let mut best = Match {
            entrance,
            title_terms,
            ..Default::default()
        };
        let mut offset = 0;
        let mut start = 0;
        let mut consider = |stop: usize| {
            let text = &record.content[start..stop];
            let end = offset + text.chars().count();
            let matched = self.matches(text);
            if best.end == 0 || matched.len() > best.matched.len() {
                best.start = offset;
                best.end = end;
                best.matched.clear();
                best.matched.extend_from_slice(matched);
            }
            offset = end;
            start = stop;
        };
        // Keep reviewed decisions together. With imported material choose
        // a real sentence or paragraph, preserving Unicode offsets.
        let intact = matches!(
            record.purpose,
            Some(
                MemoryPurpose::UserPreference
                    | MemoryPurpose::DesignDecision
                    | MemoryPurpose::CausalLesson
            )
        );
        if !intact {
            let mut prior = None;
            for (i, c) in record.content.char_indices() {
                if let Some(p) = prior {
                    let script_boundary = char::is_alphanumeric(p)
                        && c.is_alphanumeric()
                        && char::is_ascii(&p) != c.is_ascii();
                    let sentence_end = matches!(p, '\n' | '。' | '！' | '？' | '!' | '?')
                        || (p == '.' && !c.is_ascii_alphanumeric());
                    if script_boundary || sentence_end {
                        consider(i);
                    }
                }
                prior = Some(c);
            }
        }
        consider(record.content.len());
        best.global = record.scope == "global";
        if best.global && !self.explicit {
            // A named subject at the start of a title or a distinctive identifier
            // (including acronyms) is useful even inside a long mixed-language goal.
            best.named_topic = record
                .title
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|s| !s.is_empty())
                .any(|name| {
                    name.len() >= 3
                        && (record.title.starts_with(name)
                            || name.bytes().skip(1).any(|b| b.is_ascii_uppercase()))
                        && name.bytes().any(|b| b.is_ascii_alphabetic())
                        && self.words.binary_search(&name.to_ascii_lowercase()).is_ok()
                });
        }
        best.lexical = best.title_terms.len().max(best.matched.len()) as f32 / total;
        best.matched.extend_from_slice(&best.title_terms);
        best.matched.sort_unstable();
        best.matched.dedup();
        best
    }
}

impl MemoryService {
    /// Score eligible source records for unmet needs. Vector reads are keyed to
    /// this candidate set; a failed plugin yields lexical discovery immediately.
    pub(super) async fn search_queries(
        &self, settings: &EmbeddingSettings, records: &[MemoryRecord], queries: &[Query<'_>],
        explicit: bool, policy: &Policy,
    ) -> Result<(Vec<Scores>, u32, bool, Vectors)> {
        let mut docs = Vectors::new();
        let mut billed = 0;
        let mut encoded = Vec::new();
        let mut complete = true;
        if policy.semantic > 0.0 && !queries.is_empty() && !records.is_empty() && self.embeddings.available(settings) {
            let space = self.embeddings.key(settings);
            let ids = serde_json::to_string(&records.iter().map(|r| &r.id).collect::<Vec<_>>())?;
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT memory_id,vector FROM memory_vectors WHERE model_key=? AND memory_id IN (SELECT value FROM json_each(?))")
                .bind(&space).bind(ids).fetch_all(&self.store.pool).await?;
            if !rows.is_empty() {
                let texts = queries.iter().map(|q| q.text.clone()).collect();
                match self.embeddings.embed_billed(settings, texts, true).await {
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
        let mut results = Vec::with_capacity(queries.len());
        for (i, query) in queries.iter().enumerate() {
            let mut matcher = Matcher::new(&query.words, explicit, records.len() > 1);
            let mut found = Vec::with_capacity(records.len());
            for r in records {
                let mut m = matcher.search(r, policy);
                if let Some(value) = encoded.get(i).zip(docs.get(&r.id)).and_then(|(q,v)| super::cosine(q,v)) {
                    m.semantic = value;
                    m.indexed = true;
                }
                found.push(m);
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
pub(super) fn same_claim(a: &MemoryRecord, b: &MemoryRecord, vectors: &Vectors, policy: &Policy) -> bool {
    if a.purpose != b.purpose || a.status != b.status || a.valid_from != b.valid_from ||
        a.valid_until != b.valid_until || !a.source_ids.iter().any(|s| b.source_ids.contains(s)) { return false; }
    // query_words already sorts and deduplicates. Only inspect qualifiers
    // and vectors for pairs with enough shared words to be the same claim.
    let aw = query_words(&a.content);
    let bw = query_words(&b.content);
    if aw.is_empty() || bw.is_empty() { return false; }
    let common = aw.iter().filter(|w| bw.binary_search(w).is_ok()).count();
    let overlap = common as f32 / (aw.len() + bw.len() - common) as f32;
    if overlap < policy.shared.min(policy.duplicate) { return false; }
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
    overlap >= policy.duplicate || vectors.get(&a.id).zip(vectors.get(&b.id))
        .and_then(|(x, y)| super::cosine(x, y))
        .is_some_and(|v| v >= policy.similarity)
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
pub(super) fn covered(text: &str, context: &[&str], policy: &Policy) -> bool {
    let text = text.trim();
    // A bare identifier may be the query itself, without conveying the fact.
    text.chars().nth(policy.literal_chars - 1).is_some() && context.iter().any(|part| part.contains(text))
}

/// Calibrate against this role's eligible corpus. Raw cosine from different
/// embedding spaces has no portable relevance threshold (e5 is often high
/// even for unrelated material). Lexical evidence also depends on how common
/// the matching terms are in this project. Keep these adjustments out of the
/// versioned search index so a changed distribution needs no re-embedding.
pub(super) fn calibrate(
    scores: &mut [Match],
    query: &Query<'_>,
    explicit: bool,
    policy: &Policy,
) {
    let words = &query.words;
    if words.is_empty() || scores.is_empty() {
        return;
    }
    let mut df = vec![0usize; words.len()];
    let mut cosines = Vec::new();
    for found in scores.iter() {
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
    let short_hits = words.len().div_ceil(policy.words_per_hit);
    for found in scores {
        let count = found.matched.len();
        let mass: f32 = found.matched.iter().map(|&i| weights[i]).sum();
        let topic_anchor = found.title_terms.iter().any(|&i| {
            policy.identifiable(&words[i]) && weights[i] > information * policy.specificity
        });
        let full_match = count == words.len();
        let salient_short_query = count >= short_hits
            && found
                .matched
                .iter()
                .any(|i| words[*i].chars().count() >= policy.term_chars);
        // A lone incidental word in a long request is common. A complete
        // short query or several terms identifying a small part of this corpus
        // can justify unsolicited memory. Explicit search can be broader.
        let unusual = found.semantic > q3 + policy.outlier * (q3 - q1) && cosines.len() >= policy.semantic_samples;
        // Across workspaces require evidence of the decision's topic. Sparse
        // coincidence in a long body cannot establish that its conditions apply.
        let shared_topic = found.title_terms.iter().filter(|&&i| {
            let word = &words[i];
            policy.identifiable(word)
                && (!word.is_ascii() || word.bytes().any(|b| b.is_ascii_alphabetic()))
        }).take(policy.supporting_terms).count() == policy.supporting_terms;
        let named = found.global && found.named_topic;
        let relevant = !found.global || explicit || named || shared_topic || unusual
            || (full_match && topic_anchor);
        let grounded = relevant && count > 0
            && (named || full_match
                || salient_short_query
                || (count >= policy.supporting_terms && mass >= information * policy.specificity
                    && (explicit || topic_anchor || mass >= attainable * policy.coverage))
                || (explicit && mass >= information * policy.specificity));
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

#[cfg(test)]
mod calibration_tests {
    use super::*;
    use polaris_core::RuntimeTuning;

    // Supply the token indices directly to isolate ranking from tokenization.
    fn lexical(t: &RuntimeTuning, words: &[&str], hits: usize, global: bool) -> f32 {
        let query = Query {
            source: "test",
            text: words.join(" "),
            words: words.iter().map(|w| (*w).to_owned()).collect(),
        };
        let mut scores = [
            Match {
                global,
                matched: (0..hits).collect(),
                title_terms: (0..hits).collect(),
                ..Default::default()
            },
            Match::default(),
            Match::default(),
            Match::default(),
        ];
        calibrate(&mut scores, &query, false, &Policy::from(t));
        scores[0].lexical
    }

    #[test]
    fn calibration_changes_only_the_intended_evidence_paths() {
        let mut t = RuntimeTuning::default();
        let short = &["ion", "time", "gate"];
        assert!(lexical(&t, short, 1, false) > 0.0);
        t.recall_words_per_hit = 2;
        assert_eq!(lexical(&t, short, 1, false), 0.0);
        t.recall_words_per_hit = 3;
        t.recall_term_chars = 4;
        assert_eq!(lexical(&t, short, 1, false), 0.0);
        // Local exact matches need no title anchor. Global ones still do.
        assert!(lexical(&t, &["离子束"], 1, false) > 0.0);
        assert_eq!(lexical(&t, &["离子束"], 1, true), 0.0);
        t.recall_term_chars = 3;
        assert!(lexical(&t, &["离子束"], 1, true) > 0.0);
        assert!(lexical(&t, &["gate"], 1, true) > 0.0);
        t.recall_ascii_title_chars = 5;
        assert_eq!(lexical(&t, &["gate"], 1, true), 0.0);
        t.recall_ascii_title_chars = 4;
        let long = &["sensor", "clock", "dome", "range", "pulse", "zero", "delay"];
        assert!(lexical(&t, long, 2, true) > 0.0);
        t.recall_supporting_terms = 3;
        assert_eq!(lexical(&t, long, 2, true), 0.0);
        assert!(lexical(&t, long, 3, true) > 0.0);

        let score = |t: &RuntimeTuning| {
            let mut scores = [0.1, 0.2, 0.3, 0.9].map(|semantic| Match {
                semantic, indexed: true, ..Default::default()
            });
            calibrate(&mut scores, &Query::new("test", "clock".into()), true, &Policy::from(t));
            scores[3].semantic
        };
        assert!(score(&t) > 0.0);
        t.recall_semantic_samples = 5;
        assert_eq!(score(&t), 0.0);
    }
}
