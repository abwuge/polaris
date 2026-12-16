use super::*;
use polaris_core::EmbeddingSettings;

pub(super) fn words(text: &str) -> BTreeSet<String> {
    let text = text.to_lowercase();
    let mut out = BTreeSet::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() > 1)
    {
        out.insert(word.to_string());
        let chars: Vec<_> = word.chars().collect();
        for pair in chars.windows(2).filter(|p| p.iter().all(|c| !c.is_ascii())) {
            out.insert(pair.iter().collect());
        }
    }
    out
}
fn dot(x: &[f32], y: &[f32]) -> f32 {
    if x.is_empty() || x.len() != y.len() {
        return 0.;
    }
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}
fn centered(x: &[f32], mean: &[f32]) -> Vec<f32> {
    if x.len() != mean.len() {
        return vec![];
    }
    let mut v: Vec<_> = x.iter().zip(mean).map(|(a, b)| a - b).collect();
    let norm = dot(&v, &v).sqrt();
    if norm > 0. {
        for d in &mut v {
            *d /= norm;
        }
    }
    v
}

/// A need can be the best match in its own short candidate list while
/// remaining ordinary background language from the source's perspective.
/// Compare against other source owners, without counting aliases of this
/// observation as independent neighbors. The median is robust to a dense
/// family of near-duplicate topics and does not impose a result-count cap.
fn above_source_background(node: &Node, similarity: f32, corpus: &[&&Node]) -> bool {
    let mut neighbors = BTreeMap::<&str, f32>::new();
    for other in corpus
        .iter()
        .filter(|other| other.id != node.id && other.vector.len() == node.vector.len())
    {
        let sim = dot(&node.vector, &other.vector);
        neighbors
            .entry(&other.id)
            .and_modify(|n| *n = n.max(sim))
            .or_insert(sim);
    }
    let mut background: Vec<_> = neighbors.into_values().collect();
    if background.is_empty() {
        return false;
    }
    background.sort_unstable_by(f32::total_cmp);
    let middle = background.len() / 2;
    let typical = (background[middle] + background[(background.len() - 1) / 2]) / 2.;
    similarity > typical
}

struct Hit {
    index: usize,
    specified: bool,
    exact: bool,
    inherited: bool,
    distinct: bool,
    lexical: f32,
    raw: f32,
    local: f32,
}

/// Calibrate the language of original observations separately from suggested
/// memory reading lists. A library of derivative questions must not wash out
/// a relevant primary source. No fixed number of hits is required.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum SearchScope {
    Explicit,
    NamedTask,
}

// A requested observation search is not automatic memory recall. Cache
// its selected IDs only while the settings that rank those observations agree.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Policy {
    scope: SearchScope,
    coverage_pct: u32,
    outlier_pct: u32,
}

impl Policy {
    pub(super) fn new(t: &polaris_core::RuntimeTuning, scope: SearchScope) -> Self {
        Self { scope, coverage_pct: t.history_coverage_pct, outlier_pct: t.history_outlier_pct }
    }

    fn covers(&self, hits: usize, terms: usize) -> bool {
        hits * 100 >= terms * self.coverage_pct as usize
    }

    fn boundary(&self, lower: f32, upper: f32) -> f32 {
        upper + self.outlier_pct as f32 / 100.0 * (upper - lower)
    }
}

pub(super) async fn select(
    service: &MemoryService,
    settings: &EmbeddingSettings,
    need: &str,
    nodes: &[Node],
    inherited: &BTreeSet<String>,
    policy: Policy,
    background: Option<&str>,
) -> (Vec<usize>, u32, bool) {
    let terms = words(need);
    if nodes.is_empty() || terms.is_empty() {
        return (vec![], 0, true);
    }
    let use_vectors =
        nodes.iter().any(|n| !n.vector.is_empty()) && service.embeddings.available(settings);
    let mut questions = vec![need.to_owned(), String::new()];
    if let Some(goal) = background {
        questions.push(goal.to_owned());
        questions.push(format!("{goal}\n{need}"));
    }
    let (vectors, tokens) = if use_vectors {
        service
            .embeddings
            .embed_billed(settings, questions, true)
            .await
            .unwrap_or_default()
    } else {
        (vec![], 0)
    };
    let query = vectors.first().map(Vec::as_slice).unwrap_or_default();
    let null = vectors.get(1).map(Vec::as_slice).unwrap_or_default();
    let mut found = Vec::new();
    for memory in [false, true] {
        let group: Vec<_> = nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.sources.iter().all(|s| matches!(s, Source::Memory { .. })) == memory)
            .collect();
        if group.is_empty() {
            continue;
        }
        let mut by_label = BTreeMap::<&str, Vec<(usize, &Node)>>::new();
        for (index, node) in group {
            by_label.entry(&node.topic).or_default().push((index, node));
        }
        let unique: BTreeMap<_, _> = by_label
            .iter()
            .map(|(&topic, nodes)| (topic, nodes[0].1))
            .collect();
        let labels: BTreeMap<_, _> = unique.keys().map(|key| (*key, words(key))).collect();
        let mut document_frequency = BTreeMap::new();
        for terms in labels.values() {
            for t in terms {
                *document_frequency.entry(t).or_insert(0usize) += 1;
            }
        }
        let with_vectors: Vec<_> = unique
            .values()
            .filter(|n| !query.is_empty() && n.vector.len() == query.len())
            .collect();
        let mut mean = vec![0f32; query.len()];
        for n in &with_vectors {
            for (out, val) in mean.iter_mut().zip(&n.vector) {
                *out += val / with_vectors.len() as f32;
            }
        }
        let conditioned = vectors.get(2).zip(vectors.get(3));
        let best_conditioned = conditioned.and_then(|(_, pair)| {
            with_vectors
                .iter()
                .map(|node| dot(pair, &node.vector))
                .max_by(f32::total_cmp)
        });
        let cq = centered(query, &mean);
        let cn = centered(null, &mean);
        let mut evidence = Vec::new();
        let mut raw_distribution = Vec::new();
        let mut strongest_lex = 0f32;
        let mut strongest_local = f32::NEG_INFINITY;
        for (&label, node) in &unique {
            let bag = &labels[label];
            let hits: Vec<_> = terms.intersection(bag).collect();
            let information: f32 = hits
                .iter()
                .map(|t| {
                    ((unique.len() + 1) as f32 / *document_frequency.get(*t).unwrap_or(&1) as f32)
                        .ln()
                })
                .sum();
            let lexical = information / (bag.len().max(1) as f32).sqrt();
            let cv = centered(&node.vector, &mean);
            let local = dot(&cq, &cv);
            let raw = dot(query, &node.vector);
            let informative = !query.is_empty()
                && !node.vector.is_empty()
                && raw > dot(query, null).max(dot(&node.vector, null));
            let specific = informative && local > dot(&cq, &cn).max(dot(&cv, &cn));
            let shared_id = hits.iter().any(|t| t.contains('_'));
            // Lexical fallback requires distinctive evidence beyond a common
            // query term. Covering either whole title is also a direct match.
            let lexical_only = !hits.is_empty()
                && (hits.len() == bag.len()
                    || hits.len() == terms.len()
                    || information > ((unique.len() + 1) as f32).ln()
                        && (policy.covers(hits.len(), bag.len())
                            || policy.covers(hits.len(), terms.len())
                            || shared_id));
            if !cv.is_empty() {
                raw_distribution.push(raw);
                strongest_local = strongest_local.max(local);
            }
            strongest_lex = strongest_lex.max(lexical);
            evidence.push((
                label,
                lexical,
                lexical_only,
                raw,
                local,
                informative,
                specific,
            ));
        }
        raw_distribution.sort_by(f32::total_cmp);
        let strongest_raw = raw_distribution.last().copied();
        let upper = raw_distribution
            .get(3 * raw_distribution.len() / 4)
            .copied();
        let lower = raw_distribution.get(raw_distribution.len() / 4).copied();
        let boundary = upper.zip(lower).map(|(q3, q1)| policy.boundary(q1, q3));
        for (label, lex, lexical_only, raw, local, informative, specific) in evidence {
            // In a dense domain, require agreement of raw semantic similarity
            // with either distinctive wording or the corpus-centered direction.
            let semantic = informative
                && specific
                && (boundary.is_some_and(|b| raw > b)
                    || Some(raw) == strongest_raw
                        && (local == strongest_local || lex > 0. && lex == strongest_lex))
                && above_source_background(unique[label], raw, &with_vectors);
            // A short continuation may omit an entity established by its
            // original task. Use the combined question to resolve that
            // ambiguity only if the new request supplies positive evidence
            // beyond the old assignment on its own.
            let contextual = informative
                && conditioned.is_some_and(|(original, pair)| {
                    let node = unique[label];
                    let match_score = dot(pair, &node.vector);
                    Some(match_score) == best_conditioned
                        && match_score > dot(original, &node.vector)
                        && above_source_background(node, match_score, &with_vectors)
                });
            for (i, node) in &by_label[label] {
                let exact = need.trim().eq_ignore_ascii_case(label.trim())
                    || (!label.trim().is_empty() && need.contains(label.trim()));
                let specified = node
                    .sources
                    .iter()
                    .any(|s| matches!(s,Source::File(f) if need.contains(&f.path)));
                // With no independent background, an already used family
                // source or an explicit request supplies the missing intent.
                let witnessed = with_vectors.len() == 1 && informative;
                if exact
                    || specified
                    || lexical_only
                    || semantic
                    || contextual
                    || witnessed
                    || policy.scope == SearchScope::NamedTask && informative && Some(raw) == strongest_raw
                {
                    found.push(Hit {
                        index: *i,
                        specified,
                        exact,
                        inherited: inherited.contains(&node.id),
                        distinct: semantic || contextual,
                        lexical: lex,
                        raw,
                        local,
                    });
                }
            }
        }
    }
    found.sort_by(|a, b| {
        b.specified
            .cmp(&a.specified)
            .then(b.exact.cmp(&a.exact))
            .then(b.distinct.cmp(&a.distinct))
            .then(b.inherited.cmp(&a.inherited))
            .then(b.lexical.total_cmp(&a.lexical))
            .then(b.raw.total_cmp(&a.raw))
            .then(b.local.total_cmp(&a.local))
    });
    (
        found.into_iter().map(|h| h.index).collect(),
        tokens,
        !use_vectors || !query.is_empty(),
    )
}

#[test]
fn history_semantic_margin_is_independent_of_memory_outliers() {
    let mut tuning = polaris_core::RuntimeTuning::default();
    let boundary = |t: &polaris_core::RuntimeTuning| Policy::new(t, SearchScope::Explicit).boundary(0.25, 0.50);
    assert_eq!(boundary(&tuning), 0.875);
    tuning.recall_outlier_pct = 0;
    assert_eq!(boundary(&tuning), 0.875);
    tuning.history_outlier_pct = 100;
    assert_eq!(boundary(&tuning), 0.75);
}
