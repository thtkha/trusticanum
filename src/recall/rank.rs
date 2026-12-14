//! Full-scope lexical statistics plus bounded keyword, cached-vector and
//! cold-vector candidate pools. Rank evidence, not projects or upload times.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;

use super::{
    Category, Hit, Response, clip,
    sources::{Item, Sources},
    vectors::Scorer,
};
use crate::search::SearchMode;

// Most requests only need one pass. Larger collections get a streaming
// statistics pass and a bounded scoring pass instead of retaining the corpus.
const WINDOW: usize = 4096;
const POOL: usize = 512;

pub(super) struct Candidate {
    pub hit: Hit,
    tf: Vec<u16>,
    words: usize,
    phrase: bool,
    keyword: f32,
    event_hash: Option<String>,
    #[cfg(feature = "inference")]
    pub input: String,
    pub similarity: Option<f32>,
}

pub(super) struct Ranking {
    query: String,
    terms: HashMap<String, usize>,
    df: Vec<usize>,
    total_words: usize,
    mode: SearchMode,
    documents: usize,
}

pub(super) struct Pool {
    requested: SearchMode,
    scorer: Option<Scorer>,
    fallback: Option<String>,
    examined: usize,
    excluded_lookups: usize,
    cached: usize,
    rows: Vec<Candidate>,
}

fn matches_key(query: &str, key: &str) -> bool {
    key == query || key.split_once(':').is_some_and(|(_, id)| id == query)
}

fn hide_lookup(category: Option<Category>, item: &Item, query: &str) -> bool {
    category.is_none() && item.lookup && !matches_key(query, &item.hit.key)
}

fn stop(t: &str) -> bool {
    matches!(
        t,
        "a" | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "be"
            | "been"
            | "by"
            | "can"
            | "could"
            | "did"
            | "do"
            | "does"
            | "for"
            | "from"
            | "had"
            | "has"
            | "have"
            | "how"
            | "i"
            | "in"
            | "is"
            | "it"
            | "me"
            | "my"
            | "of"
            | "on"
            | "or"
            | "our"
            | "remember"
            | "show"
            | "some"
            | "something"
            | "that"
            | "the"
            | "this"
            | "to"
            | "us"
            | "was"
            | "we"
            | "were"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "why"
            | "will"
            | "with"
            | "would"
            | "you"
            | "about"
            | "after"
            | "before"
            | "there"
            | "there's"
            | "your"
    )
}

fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.match_indices(|c: char| !c.is_alphanumeric())
        .map(|(i, c)| (i, c.len()))
        .chain(std::iter::once((text.len(), 0)))
        .scan(0, move |start, (end, len)| {
            let from = *start;
            *start = end + len;
            Some((from, &text[from..end]))
        })
        .filter(|(_, term)| !term.is_empty())
}

fn stem(s: &str) -> &str {
    if s.len() > 4 && !s.ends_with("ss") && !s.ends_with("us") && !s.ends_with("is") {
        s.strip_suffix('s').unwrap_or(s)
    } else {
        s
    }
}

pub(super) fn passage(body: &str, at: usize) -> String {
    let start = body.floor_char_boundary(at.saturating_sub(84).min(body.len()));
    let mut text = clip(&body[start..], 300);
    if start != 0 {
        text.insert(0, '…');
    }
    text.trim().to_owned()
}

#[cfg(feature = "inference")]
fn semantic_input(hit: &Hit, body: &str) -> String {
    // Limit inference work per source, not retained evidence. Failures are
    // often at the end of long logs. Exact keyword matching sees every byte.
    let mut text = String::new();
    if !body.starts_with(&hit.title) && !hit.key.starts_with("event:") {
        text.push_str(&hit.title);
        text.push('\n');
    }
    if body.len() <= 1100 {
        text.push_str(body);
    } else {
        text.push_str(&body[..body.floor_char_boundary(600)]);
        text.push_str("\n…\n");
        text.push_str(&body[body.ceil_char_boundary(body.len() - 490)..]);
    }
    if text.trim().is_empty() {
        text = hit.title.clone();
    }
    text
}

// Lowercasing may expand one character into several bytes (for example
// capital dotted I). A match position in that string isn't an evidence offset.
pub(super) fn original_offset(body: &str, folded: usize) -> usize {
    if folded == 0 || body.is_ascii() {
        return folded;
    }
    let mut at = 0;
    for (pos, c) in body.char_indices() {
        at += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if at > folded {
            return pos;
        }
    }
    body.len()
}

impl Ranking {
    pub fn new(query: &str, mode: SearchMode) -> Self {
        let query = query.trim().to_lowercase();
        let mut terms = HashMap::new();
        for (_, t) in words(&query).filter(|(_, t)| !stop(t)) {
            let index = terms.len();
            terms.entry(stem(t).to_owned()).or_insert(index);
            if terms.len() == 32 {
                break;
            }
        }
        let df = vec![0; terms.len()];
        Self {
            query,
            terms,
            df,
            total_words: 0,
            mode,
            documents: 0,
        }
    }

    fn measure(&self, item: Item, retain: bool) -> Candidate {
        let mut hit = item.hit;
        let mut tf = vec![0u16; self.df.len()];
        let mut length = 0;
        let mut best = 0;
        let mut best_count = 0;
        let mut group = 0u32;
        let mut window = 0;
        let mut phrase = matches_key(&self.query, &hit.key);
        for (text, weight, body) in [
            (&item.body, 1, true),
            (&hit.title, 3, false),
            (&hit.location, 1, false),
        ] {
            let lower = text.to_lowercase();
            if let Some(pos) = lower.find(&self.query) {
                if body {
                    best = pos;
                }
                phrase = true;
            }
            if self.terms.is_empty() {
                continue;
            }
            for (at, t) in words(&lower) {
                length += 1;
                if let Some(&i) = self.terms.get(stem(t)) {
                    tf[i] = tf[i].saturating_add(weight);
                    if body && !phrase && retain {
                        if at.saturating_sub(window) > 160 {
                            window = at;
                            group = 0;
                        }
                        group |= 1u32 << i;
                        if group.count_ones() > best_count {
                            best_count = group.count_ones();
                            best = window;
                        }
                    }
                }
            }
        }
        if retain {
            hit.excerpt = passage(&item.body, original_offset(&item.body, best));
        }
        #[cfg(feature = "inference")]
        let input = if retain && self.mode != SearchMode::Keyword {
            semantic_input(&hit, &item.body)
        } else {
            String::new()
        };
        Candidate {
            hit,
            tf,
            words: length,
            phrase,
            keyword: 0.0,
            event_hash: item.event_hash,
            #[cfg(feature = "inference")]
            input,
            similarity: None,
        }
    }

    pub fn collect(
        mut self,
        sources: &Sources<'_>,
        category: Option<Category>,
        root: Option<&Path>,
        write: bool,
    ) -> Result<Pool> {
        let mut small = Vec::new();
        let mut excluded_lookups = 0;
        sources.visit(category, None, |item| {
            if hide_lookup(category, &item, &self.query) {
                excluded_lookups += 1;
                return Ok(());
            }
            let row = self.measure(item, self.documents < WINDOW);
            for (df, tf) in self.df.iter_mut().zip(&row.tf) {
                *df += usize::from(*tf > 0);
            }
            self.total_words += row.words;
            self.documents += 1;
            if self.documents <= WINDOW {
                small.push(row);
            } else if self.documents == WINDOW + 1 {
                small.clear();
            }
            Ok(())
        })?;
        let n = self.documents as f32;
        let avg = (self.total_words as f32 / n.max(1.0)).max(1.0);
        let idf: Vec<_> = self
            .df
            .iter()
            .map(|&df| ((n + 1.) / (df as f32 + 0.5)).ln())
            .collect();
        let mut pool = Pool {
            requested: self.mode,
            examined: 0,
            rows: Vec::new(),
            fallback: None,
            scorer: None,
            cached: 0,
            excluded_lookups,
        };
        if self.mode != SearchMode::Keyword && self.documents > 0 {
            match Scorer::new(root, write, &self.query) {
                Ok(scorer) => pool.scorer = Some(scorer),
                Err(error) if self.mode == SearchMode::Hybrid => {
                    pool.fallback = Some(error.to_string())
                }
                Err(error) => return Err(error),
            }
        }
        let mut score = |mut row: Candidate| {
            pool.examined += 1;
            let matched = row.tf.iter().filter(|&&n| n > 0).count();
            // A single common word from a longer unsupported question should
            // not look like an answer. Full literal phrases remain searchable.
            if row.phrase || matched >= 2 || (matched == 1 && idf.len() <= 2) {
                let coverage = matched as f32 / idf.len().max(1) as f32;
                let norm = 1.2 * (0.6 + 0.4 * (row.words as f32 / avg).min(4.0));
                let bm25: f32 = row
                    .tf
                    .iter()
                    .zip(&idf)
                    .map(|(&tf, &idf)| {
                        let tf = f32::from(tf);
                        idf * tf * 2.2 / (tf + norm)
                    })
                    .sum();
                row.keyword = bm25 * (0.6 + coverage) + if row.phrase { 4.0 } else { 0.0 };
            }
            if let Some(scorer) = &pool.scorer {
                row.similarity = scorer.cached(&row);
                pool.cached += usize::from(row.similarity.is_some());
            } else if row.keyword == 0.0 {
                return;
            }
            pool.rows.push(row);
            if pool.rows.len() >= WINDOW {
                pool.prune();
            }
        };
        if self.documents > WINDOW {
            sources.visit(category, None, |item| {
                if !hide_lookup(category, &item, &self.query) {
                    score(self.measure(item, true));
                }
                Ok(())
            })?;
        } else {
            for row in small {
                score(row);
            }
        }
        pool.prune();
        Ok(pool)
    }
}

impl Pool {
    fn prune(&mut self) {
        // Only group *identical* tool evidence within a project and provider.
        // Never fold two record versions, or successes and failures with the
        // same first 300 bytes. Prefer the earliest occurrence for stable links.
        self.rows.sort_by(|a, b| {
            b.keyword
                .total_cmp(&a.keyword)
                .then_with(|| a.hit.timestamp_ms.cmp(&b.hit.timestamp_ms))
                .then_with(|| a.hit.key.cmp(&b.hit.key))
        });
        let mut seen: HashMap<_, usize> = HashMap::new();
        let mut distinct: Vec<Candidate> = Vec::with_capacity(self.rows.len());
        for row in self.rows.drain(..) {
            if let Some(hash) = &row.event_hash {
                let key = (
                    row.hit.project_id.clone(),
                    row.hit.source.clone(),
                    row.hit.kind.clone(),
                    hash.clone(),
                );
                if let Some(&index) = seen.get(&key) {
                    distinct[index].hit.occurrences += row.hit.occurrences;
                    continue;
                }
                seen.insert(key, distinct.len());
            }
            distinct.push(row);
        }
        self.rows = distinct;
        if self.rows.len() <= POOL {
            return;
        }
        let mut warm: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.similarity.map(|s| (i, s)))
            .collect();
        warm.sort_by(|a, b| b.1.total_cmp(&a.1));
        let top: HashSet<_> = warm.into_iter().take(POOL).map(|(i, _)| i).collect();
        let mut cold = 0;
        let mut index = 0;
        self.rows.retain(|row| {
            let i = index;
            index += 1;
            let pending = self.scorer.is_some() && row.similarity.is_none();
            cold += usize::from(pending);
            (i < POOL && row.keyword > 0.) || (pending && cold <= POOL) || top.contains(&i)
        });
    }

    pub fn finish(mut self, limit: usize) -> Result<Response> {
        let mut coverage = self.cached;
        if let Some(mut scorer) = self.scorer.take() {
            match scorer.fill(&mut self.rows) {
                Ok(added) => coverage += added,
                Err(error) if self.requested == SearchMode::Hybrid => {
                    self.fallback = Some(error.to_string());
                    coverage = 0;
                    for row in &mut self.rows {
                        row.similarity = None;
                    }
                }
                Err(error) => return Err(error),
            }
        }
        let effective = if self.fallback.is_some() {
            SearchMode::Keyword
        } else {
            self.requested
        };
        let mut ranked = Vec::new();
        let mut vectors: Vec<_> = self.rows.iter().filter_map(|row| row.similarity).collect();
        vectors.sort_by(|a, b| b.total_cmp(a));
        for (i, mut row) in self.rows.into_iter().enumerate() {
            let kw = effective != SearchMode::Semantic && row.keyword > 0.;
            let cos = row.similarity.unwrap_or(0.);
            let sem = cos >= 0.58 && cos >= vectors.first().copied().unwrap_or_default() - 0.12;
            if !kw && !sem {
                continue;
            }
            // Reciprocal rank fusion, with a separate exact-phrase bonus.
            let mut score = 0.0;
            if kw {
                score += 1.0 / (12. + i as f32);
            }
            if sem {
                let rank = vectors.partition_point(|&v| v > cos);
                score += 0.95 / (12. + rank as f32);
            }
            if kw && row.phrase {
                score += 0.08;
            }
            row.hit.matched_by = Some(
                match (kw, sem) {
                    (true, true) => "hybrid",
                    (true, false) => "keyword",
                    _ => "semantic",
                }
                .to_owned(),
            );
            ranked.push((score, row.hit));
        }
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let results = ranked.into_iter().take(limit).map(|(_, hit)| hit).collect();
        Ok(Response::Matches {
            requested_mode: self.requested,
            effective_mode: effective,
            fallback_reason: self.fallback,
            examined: self.examined,
            excluded_lookups: self.excluded_lookups,
            semantic_coverage: coverage,
            results,
        })
    }
}
