//! Permission-checked resource snapshots, history and optimistic mutations.
use super::{Service, config::Grants, write::WriteError};
use crate::format::{
    AuthoredRevision, Change, ConflictStatus, Fact, FactRef, Header, Provenance, ResourceKind,
    Revision, Source, SourceType,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::SystemTime,
};
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct SourceMetadata {
    pub source_id: Uuid,
    pub source_type: SourceType,
    pub identifier: String,
    pub project_keys: Vec<String>,
}

impl From<&Header> for SourceMetadata {
    fn from(header: &Header) -> Self {
        Self {
            source_id: header.source_id,
            source_type: header.source_type,
            identifier: header.identifier.clone(),
            project_keys: header.project_keys.clone(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SourceAccess {
    pub source_id: Uuid,
    pub readable: bool,
    pub writable: bool,
    pub available: bool,
    pub metadata: Option<SourceMetadata>,
}

#[derive(Debug, Serialize)]
pub struct Version {
    pub revision_id: Uuid,
    pub installation_id: Uuid,
    pub parents: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub revised_at: DateTime<Utc>,
    pub change: Change,
}

impl Version {
    fn visible(row: &AuthoredRevision, grants: &Grants) -> Self {
        let rev = &row.revision;
        let mut change = rev.change.clone();
        if let Change::Conflict { members, .. } = &mut change {
            members.retain(|member| grants.read.contains(&member.source_id));
        }
        Self {
            revision_id: rev.revision_id,
            installation_id: row.installation_id,
            parents: rev.parents.clone(),
            created_at: rev.created_at,
            revised_at: rev.revised_at,
            change,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ResourceView {
    pub source_id: Uuid,
    pub resource_id: Uuid,
    pub kind: ResourceKind,
    pub heads: Vec<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<Vec<Version>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct CatalogFilters {
    pub include_deleted: bool,
    pub status: Option<ConflictStatus>,
    pub member_source_id: Option<Uuid>,
    pub member_fact_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub enum Snapshot {
    Fact {
        assertion: String,
        #[serde(default)]
        tags: Vec<String>,
        provenance: Vec<Provenance>,
    },
    Conflict {
        members: Option<Vec<FactRef>>,
        reason: String,
        status: ConflictStatus,
        resolution: Option<String>,
    },
}

impl Snapshot {
    pub(crate) fn kind(&self) -> ResourceKind {
        match self {
            Self::Fact { .. } => ResourceKind::Fact,
            Self::Conflict { .. } => ResourceKind::Conflict,
        }
    }

    fn into_change(
        self,
        grants: &Grants,
        parents: &[&AuthoredRevision],
    ) -> Result<Change, CatalogError> {
        Ok(match self {
            Self::Fact {
                assertion,
                tags,
                provenance,
            } => Change::Fact {
                assertion,
                tags,
                provenance,
            },
            Self::Conflict {
                members,
                reason,
                status,
                resolution,
            } => {
                let mut old = BTreeSet::new();
                for parent in parents {
                    if let Change::Conflict { members, .. } = &parent.revision.change {
                        old.extend(members.iter().cloned());
                    }
                }
                let members = match members {
                    Some(mut members) => {
                        if members
                            .iter()
                            .any(|member| !grants.read.contains(&member.source_id))
                        {
                            return Err(CatalogError::Denied);
                        }
                        if members.is_empty() {
                            return Err(CatalogError::Invalid(
                                "an explicit member list must not be empty",
                            ));
                        }
                        // A client replaces only links it is authorized to see. Always keep hidden links.
                        members.extend(
                            old.into_iter()
                                .filter(|member| !grants.read.contains(&member.source_id)),
                        );
                        members
                    }
                    None if !old.is_empty() => old.into_iter().collect(),
                    None => {
                        return Err(CatalogError::Invalid(
                            "new conflicts require at least one member",
                        ));
                    }
                };
                Change::Conflict {
                    members,
                    reason,
                    status,
                    resolution,
                }
            }
        })
    }
}

#[derive(Debug)]
pub enum Mutation {
    Create(Snapshot),
    Update {
        resource_id: Uuid,
        expected_heads: Vec<Uuid>,
        snapshot: Snapshot,
    },
    Delete {
        resource_id: Uuid,
        expected_heads: Vec<Uuid>,
    },
}

#[derive(Debug, Serialize)]
pub struct Receipt {
    pub source_id: Uuid,
    pub resource_id: Uuid,
    pub revision_id: Uuid,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("resource or source not found")]
    NotFound,
    #[error("operation not permitted")]
    Denied,
    #[error("registered source is unavailable")]
    Unavailable,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("tag {0:?} already exists in this source")]
    TagExists(String),
    #[error("tag {0:?} is in use; remove it from facts before deleting it")]
    TagInUse(String),
    #[error("tag change committed, but post-write work failed: {0:#}")]
    TagCommitted(anyhow::Error),
    #[error("{0}")]
    State(#[from] crate::format::FormatError),
    #[error(transparent)]
    Write(#[from] WriteError),
    #[error("resource change committed, but post-write work failed: {1:#}")]
    Committed(Receipt, anyhow::Error),
}

impl Service {
    pub fn source_access(&mut self, client: &str) -> Result<Vec<SourceAccess>, CatalogError> {
        self.reconcile();
        let grants = self
            .config
            .clients
            .get(client)
            .ok_or(CatalogError::Denied)?;
        Ok(grants
            .read
            .union(&grants.write)
            .map(|id| {
                let slot = self
                    .sources
                    .get_mut(id)
                    .unwrap()
                    .get_mut()
                    .expect("source mutex poisoned");
                let readable = grants.read.contains(id);
                SourceAccess {
                    source_id: *id,
                    readable,
                    writable: grants.write.contains(id),
                    available: slot.ready.is_some(),
                    metadata: slot
                        .ready
                        .as_ref()
                        .filter(|_| readable)
                        .map(|ready| (&ready.header).into()),
                }
            })
            .collect())
    }

    pub(super) fn read_catalog(
        &mut self,
        client: &str,
        source: Uuid,
    ) -> Result<(Source, &Grants), CatalogError> {
        self.reconcile();
        let grants = self
            .config
            .clients
            .get(client)
            .ok_or(CatalogError::NotFound)?;
        if !grants.read.contains(&source) {
            return Err(CatalogError::NotFound);
        }
        let slot = self
            .sources
            .get_mut(&source)
            .unwrap()
            .get_mut()
            .expect("source mutex poisoned");
        let ready = slot.ready.as_ref().ok_or(CatalogError::Unavailable)?;
        Ok((Source::parse(&ready.bytes)?, grants))
    }

    pub fn get_resource(
        &mut self,
        client: &str,
        source_id: Uuid,
        kind: ResourceKind,
        resource: Uuid,
    ) -> Result<ResourceView, CatalogError> {
        let (source, grants) = self.read_catalog(client, source_id)?;
        let head_ids = source
            .heads()
            .get(&resource)
            .ok_or(CatalogError::NotFound)?;
        let rows: Vec<_> = source
            .revisions()
            .iter()
            .filter(|row| {
                row.revision.resource_id == resource && row.revision.change.resource_kind() == kind
            })
            .collect();
        if rows.is_empty() {
            return Err(CatalogError::NotFound);
        }
        let mut heads: Vec<_> = rows
            .iter()
            .filter(|row| head_ids.contains(&row.revision.revision_id))
            .map(|row| Version::visible(row, grants))
            .collect();
        heads.sort_unstable_by_key(|row| row.revision_id);
        let history = (kind != ResourceKind::Fact).then(|| {
            rows.into_iter()
                .map(|row| Version::visible(row, grants))
                .collect()
        });
        Ok(ResourceView {
            source_id,
            resource_id: resource,
            kind,
            heads,
            history,
        })
    }

    pub fn list_resources(
        &mut self,
        client: &str,
        source_id: Uuid,
        kind: ResourceKind,
        filters: CatalogFilters,
    ) -> Result<Vec<ResourceView>, CatalogError> {
        let (source, grants) = self.read_catalog(client, source_id)?;
        let member = match (filters.member_source_id, filters.member_fact_id) {
            (Some(source_id), Some(fact_id)) => Some(FactRef { source_id, fact_id }),
            (None, None) => None,
            _ => {
                return Err(CatalogError::Invalid(
                    "member_source_id and member_fact_id must be provided together",
                ));
            }
        };
        if kind == ResourceKind::Fact && (member.is_some() || filters.status.is_some()) {
            return Err(CatalogError::Invalid(
                "status and member filters apply only to conflicts",
            ));
        }
        if member
            .as_ref()
            .is_some_and(|fact| !grants.read.contains(&fact.source_id))
        {
            return Ok(Vec::new());
        }
        let mut groups = BTreeMap::<Uuid, Vec<_>>::new();
        for row in source.revisions() {
            let rev = &row.revision;
            if rev.change.resource_kind() == kind
                && source.heads()[&rev.resource_id].contains(&rev.revision_id)
            {
                groups.entry(rev.resource_id).or_default().push(row);
            }
        }
        Ok(groups
            .into_iter()
            .filter_map(|(resource_id, rows)| {
                if !filters.include_deleted
                    && rows.iter().all(|row| row.revision.change.is_tombstone())
                {
                    return None;
                }
                if (filters.status.is_some() || member.is_some())
                    && !rows.iter().any(|row| {
                        matches!(&row.revision.change, Change::Conflict { status, members, .. }
                    if filters.status.as_ref().is_none_or(|filter| filter == status)
                    && member.as_ref().is_none_or(|filter| members.contains(filter)))
                    })
                {
                    return None;
                }
                let mut heads: Vec<_> = rows
                    .into_iter()
                    .map(|row| Version::visible(row, grants))
                    .collect();
                heads.sort_unstable_by_key(|row| row.revision_id);
                Some(ResourceView {
                    source_id,
                    resource_id,
                    kind,
                    heads,
                    history: None,
                })
            })
            .collect())
    }

    pub fn mutate_resource(
        &mut self,
        client: &str,
        source_id: Uuid,
        kind: ResourceKind,
        command: Mutation,
    ) -> Result<Receipt, CatalogError> {
        self.reconcile();
        let grants = self
            .config
            .clients
            .get(client)
            .ok_or(CatalogError::Denied)?;
        if !grants.write.contains(&source_id) {
            return Err(CatalogError::Denied);
        }
        let slot = self
            .sources
            .get_mut(&source_id)
            .unwrap()
            .get_mut()
            .expect("source mutex poisoned");
        let ready = slot.ready.as_ref().ok_or(CatalogError::Unavailable)?;
        let source = Source::parse(&ready.bytes)?;
        let now: DateTime<Utc> = SystemTime::now().into();
        let (resource_id, expected, snapshot) = match command {
            Mutation::Create(snapshot) => (Uuid::new_v4(), None, Some(snapshot)),
            Mutation::Update {
                resource_id,
                expected_heads,
                snapshot,
            } => (resource_id, Some(expected_heads), Some(snapshot)),
            Mutation::Delete {
                resource_id,
                expected_heads,
            } => (resource_id, Some(expected_heads), None),
        };
        if snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.kind() != kind)
        {
            return Err(CatalogError::Invalid(
                "snapshot kind does not match collection",
            ));
        }
        let (parents, created_at, rows) = if let Some(mut expected) = expected {
            let heads = source
                .heads()
                .get(&resource_id)
                .ok_or(CatalogError::NotFound)?;
            let rows: Vec<_> = source
                .revisions()
                .iter()
                .filter(|row| {
                    row.revision.resource_id == resource_id
                        && heads.contains(&row.revision.revision_id)
                })
                .collect();
            let first = &rows[0].revision;
            if first.change.resource_kind() != kind {
                return Err(CatalogError::NotFound);
            }
            expected.sort_unstable();
            if &expected != heads {
                return Err(WriteError::Stale.into());
            }
            (expected, first.created_at, rows)
        } else {
            (Vec::new(), now, Vec::new())
        };
        let change = match snapshot {
            Some(snapshot) => snapshot.into_change(grants, &rows)?,
            None => Change::Tombstone {
                resource_kind: kind,
            },
        };
        let mut revision = Revision {
            resource_id,
            revision_id: Uuid::new_v4(),
            parents,
            created_at,
            revised_at: now,
            change,
        };
        if matches!(&revision.change, Change::Fact { .. }) {
            revision.revision_id = Fact::from_revision(revision.clone()).token()?;
        }
        let receipt = Receipt {
            source_id,
            resource_id,
            revision_id: revision.revision_id,
        };
        match self.write_revision(client, source_id, revision) {
            Ok(()) => Ok(receipt),
            Err(WriteError::Committed(error)) => Err(CatalogError::Committed(receipt, error)),
            Err(error) => Err(error.into()),
        }
    }
}
