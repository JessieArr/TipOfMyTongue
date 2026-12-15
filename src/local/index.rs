use anyhow::Result;
use rusqlite::{Connection, OpenFlags, params};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};
use tempfile::NamedTempFile;
use uuid::Uuid;

use crate::format::{Change, ConflictStatus, Source};

pub(super) fn rebuild(path: &Path, source: &Source) -> Result<Connection> {
    // Build off to the side so that failed or interrupted rebuilds never publish a partial DB.
    let file = NamedTempFile::new_in(path.parent().expect("index path has parent"))?;
    let mut db = Connection::open(file.path())?;
    let tx = db.transaction()?;
    tx.execute_batch("
        CREATE TABLE heads (
            resource_id TEXT NOT NULL, revision_id TEXT NOT NULL PRIMARY KEY,
            resource_kind TEXT NOT NULL, snapshot TEXT NOT NULL
        );
        CREATE INDEX heads_resource ON heads (resource_id, resource_kind);
        CREATE TABLE conflict_members (
            resource_id TEXT NOT NULL, revision_id TEXT NOT NULL,
            source_id TEXT NOT NULL, fact_id TEXT NOT NULL,
            PRIMARY KEY (revision_id, source_id, fact_id)
        );
        CREATE INDEX conflict_members_fact ON conflict_members (source_id, fact_id, resource_id);
        CREATE VIRTUAL TABLE fact_fts USING fts5(resource_id UNINDEXED, revision_id UNINDEXED, assertion, tags);
    ")?;
    {
        let mut head = tx.prepare("INSERT INTO heads VALUES (?1, ?2, ?3, ?4)")?;
        let mut member = tx.prepare("INSERT INTO conflict_members VALUES (?1, ?2, ?3, ?4)")?;
        let mut fts = tx.prepare("INSERT INTO fact_fts VALUES (?1, ?2, ?3, ?4)")?;
        let heads: HashSet<_> = source.heads().values().flatten().copied().collect();
        for row in source.revisions() {
            let revision = &row.revision;
            if !heads.contains(&revision.revision_id) {
                continue;
            }
            let resource_id = revision.resource_id.to_string();
            let revision_id = revision.revision_id.to_string();
            let kind = match revision.change.resource_kind() {
                crate::format::ResourceKind::Fact => "fact",
                crate::format::ResourceKind::Conflict => "conflict",
            };
            head.execute(params![
                resource_id,
                revision_id,
                kind,
                serde_json::to_string(&revision.change)?
            ])?;
            match &revision.change {
                Change::Fact {
                    assertion, tags, ..
                } => {
                    fts.execute(params![resource_id, revision_id, assertion, tags.join(" ")])?;
                }
                Change::Conflict {
                    members,
                    status: ConflictStatus::Open,
                    ..
                } => {
                    for fact in members {
                        member.execute(params![
                            resource_id,
                            revision_id,
                            fact.source_id.to_string(),
                            fact.fact_id.to_string()
                        ])?;
                    }
                }
                _ => {}
            }
        }
    }
    tx.commit()?;
    drop(db);
    file.persist(path)?;
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(super) struct Candidate {
    pub id: Uuid,
    pub matching_heads: BTreeSet<Uuid>,
}

pub(super) fn matches(db: &Connection, query: &str) -> Result<Vec<Candidate>> {
    let mut stmt = db.prepare("SELECT resource_id, revision_id FROM fact_fts WHERE fact_fts MATCH ?1 ORDER BY rank, resource_id, revision_id")?;
    let mut rows = stmt.query([query])?;
    let mut positions = BTreeMap::new();
    let mut results = Vec::<Candidate>::new();
    while let Some(row) = rows.next()? {
        let id: Uuid = row.get::<_, String>(0)?.parse()?;
        let revision: Uuid = row.get::<_, String>(1)?.parse()?;
        let index = *positions.entry(id).or_insert_with(|| {
            let n = results.len();
            results.push(Candidate {
                id,
                matching_heads: BTreeSet::new(),
            });
            n
        });
        results[index].matching_heads.insert(revision);
    }
    Ok(results)
}

pub(super) fn heads(db: &Connection, id: Uuid, kind: &str) -> Result<Vec<(Uuid, Change)>> {
    let mut stmt = db.prepare("SELECT revision_id, snapshot FROM heads WHERE resource_id = ?1 AND resource_kind = ?2 ORDER BY revision_id")?;
    let mut rows = stmt.query(params![id.to_string(), kind])?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        results.push((
            row.get::<_, String>(0)?.parse()?,
            serde_json::from_str(&row.get::<_, String>(1)?)?,
        ));
    }
    Ok(results)
}

pub(super) fn associated_conflicts(
    db: &Connection,
    source_id: Uuid,
    fact_id: Uuid,
) -> Result<Vec<Uuid>> {
    let mut stmt = db.prepare("SELECT DISTINCT resource_id FROM conflict_members WHERE source_id = ?1 AND fact_id = ?2 ORDER BY resource_id")?;
    let mut rows = stmt.query(params![source_id.to_string(), fact_id.to_string()])?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        results.push(row.get::<_, String>(0)?.parse()?);
    }
    Ok(results)
}
