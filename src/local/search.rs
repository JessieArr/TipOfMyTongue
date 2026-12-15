use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

use super::{Ready, Service, SourceMetadata, index, semantic};
use crate::format::{Change, ConflictStatus, FactRef, Provenance, SourceType};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Filters {
    pub sources: Vec<Uuid>,
    pub types: Vec<SourceType>,
    pub projects: Vec<String>,
}

impl Filters {
    fn includes(&self, ready: &Ready) -> bool {
        let header = &ready.header;
        (self.sources.is_empty() || self.sources.contains(&header.source_id))
            && (self.types.is_empty() || self.types.contains(&header.source_type))
            && (self.projects.is_empty()
                || match header.source_type {
                    SourceType::Project => self.projects.contains(&header.identifier),
                    SourceType::MultiProject => self
                        .projects
                        .iter()
                        .any(|key| header.project_keys.contains(key)),
                    _ => false,
                })
    }
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub sources: Vec<SourceMetadata>,
    pub groups: Vec<MatchGroup>,
    pub facts: Vec<IndexedFact>,
    pub conflicts: Vec<IndexedConflict>,
    pub deferred: Vec<FactRef>,
    pub unavailable_sources: Vec<Uuid>,
    pub ranking: Ranking,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Ranking {
    Lexical,
    Hybrid,
}

#[derive(Debug, Serialize)]
pub struct MatchGroup {
    pub matched: FactRef,
    pub matching_heads: BTreeSet<Uuid>,
    pub conflicts: Vec<ConflictRef>,
}

#[derive(Debug, Serialize)]
pub struct IndexedFact {
    pub fact: FactRef,
    pub versions: Vec<FactVersion>,
    pub deletion_heads: Vec<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct FactVersion {
    pub revision_id: Uuid,
    pub assertion: String,
    pub tags: Vec<String>,
    pub provenance: Vec<Provenance>,
    pub recorded_by: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ConflictRef {
    pub source_id: Uuid,
    pub conflict_id: Uuid,
}

#[derive(Debug, Serialize)]
pub struct IndexedConflict {
    pub conflict: ConflictRef,
    pub competing_heads: bool,
    pub open_versions: Vec<OpenConflict>,
}

#[derive(Debug, Serialize)]
pub struct OpenConflict {
    pub revision_id: Uuid,
    pub reason: String,
    pub members: Vec<Member>,
}

#[derive(Debug, Serialize)]
pub struct Member {
    pub fact: FactRef,
    pub available: bool,
}

impl Service {
    /// Search readable sources. `fact_budget` counts unique active facts,
    /// including related ones. No readable conflict group is partially included.
    pub fn search(
        &mut self,
        client: &str,
        input: &str,
        filters: &Filters,
        fact_budget: usize,
    ) -> Result<SearchResult> {
        ensure!(
            self.config.clients.contains_key(client),
            "unknown local client"
        );
        lexical_query(input)?;
        let embedding = self.semantic.as_ref().and_then(|s| s.query(input));
        self.search_with_embedding(client, input, filters, fact_budget, embedding.as_deref())
    }

    pub(crate) fn search_with_embedding(
        &mut self,
        client: &str,
        input: &str,
        filters: &Filters,
        fact_budget: usize,
        embedding: Option<&[u8]>,
    ) -> Result<SearchResult> {
        ensure!(
            self.config.clients.contains_key(client),
            "unknown local client"
        );
        let query = lexical_query(input)?;
        self.reconcile();
        let grants = &self.config.clients[client];
        let available: BTreeMap<_, _> = self
            .sources
            .iter_mut()
            .filter(|(id, _)| grants.read.contains(id))
            .filter_map(|(&id, slot)| {
                Some((
                    id,
                    slot.get_mut()
                        .expect("source mutex poisoned")
                        .ready
                        .as_ref()?,
                ))
            })
            .collect();
        let unavailable_sources = grants
            .read
            .iter()
            .filter(|id| !available.contains_key(id))
            .copied()
            .collect();
        let selected: Vec<_> = available
            .iter()
            .filter(|(_, ready)| filters.includes(ready))
            .collect();
        let mut lexical = Vec::new();
        for &(source_id, ready) in &selected {
            for (rank, candidate) in index::matches(&ready.index, &query)?
                .into_iter()
                .enumerate()
            {
                lexical.push((
                    rank,
                    FactRef {
                        source_id: *source_id,
                        fact_id: candidate.id,
                    },
                    candidate.matching_heads,
                ));
            }
        }
        // Raw BM25 scores cannot be compared across source databases. Interleave
        // source-local ranks; break equal-rank ties by source/resource ID.
        lexical.sort_unstable_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        let vector_hits = embedding
            .zip(self.semantic.as_ref())
            .and_then(|(query, semantic)| {
                let mut hits = Vec::new();
                for &(source_id, ready) in &selected {
                    // All selected readable sources must have current snapshots; otherwise
                    // hybrid would favor the subset that happened to finish indexing first.
                    hits.extend(
                        semantic
                            .matches(*source_id, ready.snapshot.as_ref()?, query)
                            .ok()?,
                    );
                }
                Some(hits)
            });
        let (candidates, ranking) = match vector_hits {
            Some(hits) if !selected.is_empty() => (fuse(lexical, hits), Ranking::Hybrid),
            _ => (
                lexical
                    .into_iter()
                    .map(|(_, fact, heads)| (fact, heads))
                    .collect(),
                Ranking::Lexical,
            ),
        };
        let mut groups = Vec::new();
        let mut facts = BTreeMap::new();
        let mut conflicts = BTreeMap::new();
        let mut deferred = Vec::new();
        for (matched, matching_heads) in candidates {
            let mut group_facts = BTreeMap::new();
            let mut group_conflicts = Vec::new();
            if !facts.contains_key(&matched) {
                let fact =
                    load_fact(&available, &matched)?.context("search hit has no live head")?;
                group_facts.insert(matched.clone(), fact);
            }
            for (&owner, ready) in &available {
                for conflict_id in
                    index::associated_conflicts(&ready.index, matched.source_id, matched.fact_id)?
                {
                    let conflict = ConflictRef {
                        source_id: owner,
                        conflict_id,
                    };
                    let heads = index::heads(&ready.index, conflict_id, "conflict")?;
                    let competing_heads = heads.len() > 1;
                    let mut open_versions = Vec::new();
                    for (revision_id, change) in heads {
                        let Change::Conflict {
                            members,
                            reason,
                            status: ConflictStatus::Open,
                            ..
                        } = change
                        else {
                            continue;
                        };
                        let mut visible = Vec::new();
                        for fact in members {
                            // Do not look up or serialize anything about an unreadable member.
                            if !grants.read.contains(&fact.source_id) {
                                continue;
                            }
                            if !facts.contains_key(&fact)
                                && !group_facts.contains_key(&fact)
                                && let Some(record) = load_fact(&available, &fact)?
                            {
                                group_facts.insert(fact.clone(), record);
                            }
                            let available =
                                facts.contains_key(&fact) || group_facts.contains_key(&fact);
                            visible.push(Member { fact, available });
                        }
                        open_versions.push(OpenConflict {
                            revision_id,
                            reason,
                            members: visible,
                        });
                    }
                    group_conflicts.push(IndexedConflict {
                        conflict,
                        competing_heads,
                        open_versions,
                    });
                }
            }
            if group_facts.len() > fact_budget.saturating_sub(facts.len()) {
                deferred.push(matched);
                continue;
            }
            groups.push(MatchGroup {
                matched,
                matching_heads,
                conflicts: group_conflicts
                    .iter()
                    .map(|conflict| conflict.conflict.clone())
                    .collect(),
            });
            facts.extend(group_facts);
            for conflict in group_conflicts {
                conflicts
                    .entry(conflict.conflict.clone())
                    .or_insert(conflict);
            }
        }
        let included: BTreeSet<_> = facts
            .keys()
            .map(|fact| fact.source_id)
            .chain(conflicts.keys().map(|conflict| conflict.source_id))
            .collect();
        Ok(SearchResult {
            sources: included
                .into_iter()
                .map(|id| (&available[&id].header).into())
                .collect(),
            groups,
            facts: facts.into_values().collect(),
            conflicts: conflicts.into_values().collect(),
            deferred,
            unavailable_sources,
            ranking,
        })
    }
}

type LexicalHit = (usize, FactRef, BTreeSet<Uuid>);

fn fuse(
    lexical: Vec<LexicalHit>,
    mut vectors: Vec<semantic::Hit>,
) -> Vec<(FactRef, BTreeSet<Uuid>)> {
    // Fuse ranks, not raw BM25 or distance. Lexical gets twice the weight so
    // exact identifiers remain useful even when their embeddings are noisy.
    let mut ranked = BTreeMap::new();
    let rank_weight = |rank| 1.0 / (20 + rank) as f64;
    for (rank, fact, heads) in lexical {
        ranked.insert(fact, (2.0 * rank_weight(rank), heads));
    }
    vectors.sort_unstable_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| (&a.fact, a.revision).cmp(&(&b.fact, b.revision)))
    });
    let mut vector_ranks = BTreeMap::new();
    for hit in vectors {
        let next = vector_ranks.len();
        if next >= semantic::MAX_HITS && !vector_ranks.contains_key(&hit.fact) {
            continue;
        }
        let (score, heads) = ranked.entry(hit.fact.clone()).or_default();
        vector_ranks.entry(hit.fact).or_insert_with(|| {
            *score += rank_weight(next);
        });
        heads.insert(hit.revision);
    }
    let mut ranked: Vec<_> = ranked.into_iter().collect();
    ranked.sort_unstable_by(|(a, (sa, _)), (b, (sb, _))| sb.total_cmp(sa).then_with(|| a.cmp(b)));
    ranked
        .into_iter()
        .map(|(fact, (_, heads))| (fact, heads))
        .collect()
}

fn lexical_query(input: &str) -> Result<String> {
    ensure!(input.len() <= 4096, "lexical query exceeds 4096 bytes");
    let tokens: Vec<_> = input
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect();
    ensure!(!tokens.is_empty(), "empty lexical query");
    Ok(tokens.join(" AND "))
}

fn load_fact(available: &BTreeMap<Uuid, &Ready>, fact: &FactRef) -> Result<Option<IndexedFact>> {
    let Some(source) = available.get(&fact.source_id) else {
        return Ok(None);
    };
    let mut versions = Vec::new();
    let mut deletion_heads = Vec::new();
    for (revision_id, change) in index::heads(&source.index, fact.fact_id, "fact")? {
        match change {
            Change::Fact {
                assertion,
                tags,
                provenance,
                recorded_by,
            } => versions.push(FactVersion {
                revision_id,
                assertion,
                tags,
                provenance,
                recorded_by,
            }),
            Change::Tombstone { .. } => deletion_heads.push(revision_id),
            _ => unreachable!("index stores only fact heads for a fact"),
        }
    }
    Ok((!versions.is_empty()).then(|| IndexedFact {
        fact: fact.clone(),
        versions,
        deletion_heads,
    }))
}
