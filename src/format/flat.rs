use super::*;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// On-disk v1 fact. Declaration order is the canonical writer order.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    pub assertion: String,
    pub provenance: Vec<Provenance>,
    pub id: Uuid,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tag {
    pub tag_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    section: Section,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Section {
    Tags,
    Conflicts,
}

#[derive(Debug, Default)]
pub(crate) struct Flat {
    pub facts: Vec<(usize, Fact)>,
    pub tags: BTreeSet<String>,
    pub(super) conflicts: String,
}

pub(super) fn parse<'a>(
    header: Header,
    mut lines: impl Iterator<Item = &'a str>,
    mut offset: usize,
) -> Result<Source, FormatError> {
    let mut flat = Flat::default();
    let mut in_tags = false;
    let mut line = 2;
    while let Some(raw) = lines.next() {
        check_line(raw, line)?;
        let object: serde_json::Value = decode(raw, line)?;
        if object.get("section").is_some() {
            match decode::<Marker>(raw, line)?.section {
                Section::Tags => {
                    require(line, !in_tags, "duplicate tags section")?;
                    in_tags = true;
                }
                Section::Conflicts => {
                    let rest: Vec<_> = lines.collect();
                    flat.conflicts = std::iter::once(raw).chain(rest.iter().copied()).collect();
                    return Source::parse_revisions(
                        header,
                        rest.into_iter(),
                        offset + raw.len(),
                        line + 1,
                        flat,
                    );
                }
            }
        } else if in_tags {
            let Tag { tag_name } = decode(raw, line)?;
            require(line, valid_tag_name(&tag_name), "invalid tag_name")?;
            require(line, flat.tags.insert(tag_name), "duplicate tag_name")?;
        } else {
            flat.facts.push((line, decode(raw, line)?));
        }
        offset += raw.len();
        line += 1;
    }
    Source::parse_revisions(header, std::iter::empty(), offset, line, flat)
}

pub(crate) fn valid_tag_name(name: &str) -> bool {
    nonblank(name) && !name.chars().any(char::is_control)
}

impl Fact {
    pub(crate) fn from_revision(revision: Revision) -> Self {
        let Change::Fact {
            assertion,
            provenance,
            tags,
            ..
        } = revision.change
        else {
            unreachable!("only live facts can be flattened")
        };
        Self {
            assertion,
            provenance,
            id: revision.resource_id,
            created: revision.created_at,
            updated: revision.revised_at,
            tags,
        }
    }

    // Existing catalog/search clients and indexes use version IDs. This is a
    // content token for the one current snapshot, never persisted as history.
    pub(crate) fn token(&self) -> Result<Uuid, FormatError> {
        let bytes =
            serde_json::to_vec(self).map_err(|error| FormatError::new(1, error.to_string()))?;
        let digest = Sha256::digest(bytes);
        Ok(uuid::Builder::from_custom_bytes(digest[..16].try_into().unwrap()).into_uuid())
    }

    fn projection(&self) -> Result<Revision, FormatError> {
        let revision_id = self.token()?;
        Ok(Revision {
            resource_id: self.id,
            revision_id,
            parents: vec![],
            created_at: self.created,
            revised_at: self.updated,
            change: Change::Fact {
                assertion: self.assertion.clone(),
                provenance: self.provenance.clone(),
                tags: self.tags.clone(),
            },
        })
    }
}

impl Flat {
    pub(super) fn project(
        &self,
        rows: &mut Vec<AuthoredRevision>,
        heads: &mut BTreeMap<Uuid, Vec<Uuid>>,
    ) -> Result<(), FormatError> {
        let mut revision_ids: HashSet<_> =
            rows.iter().map(|row| row.revision.revision_id).collect();
        for (line, fact) in &self.facts {
            let line = *line;
            let revision = fact.projection()?;
            validate_revision(&revision, line)?;
            for tag in &fact.tags {
                require(
                    line,
                    self.tags.contains(tag),
                    format!("tag {tag:?} does not exist; create the tag before using it"),
                )?;
            }
            require(
                line,
                heads.insert(fact.id, vec![revision.revision_id]).is_none(),
                "duplicate resource ID",
            )?;
            require(
                line,
                revision_ids.insert(revision.revision_id),
                "duplicate snapshot token",
            )?;
            rows.push(AuthoredRevision {
                line,
                installation_id: Uuid::nil(),
                revision,
            });
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, revision: Revision) -> Result<(), FormatError> {
        let index = self
            .facts
            .iter()
            .position(|(_, fact)| fact.id == revision.resource_id);
        match revision.change {
            Change::Tombstone { .. } => {
                let index = index.ok_or_else(|| FormatError::new(1, "fact does not exist"))?;
                self.facts.remove(index);
            }
            Change::Fact { .. } => {
                let fact = Fact::from_revision(revision);
                if let Some(index) = index {
                    self.facts[index].1 = fact;
                } else {
                    self.facts.push((0, fact));
                }
            }
            _ => unreachable!("only facts can be flattened"),
        }
        Ok(())
    }

    pub(crate) fn encode(&self, header: Header) -> Result<String, FormatError> {
        let mut out = String::new();
        push(&mut out, &Record::Source(header))?;
        for (_, fact) in &self.facts {
            push(&mut out, fact)?;
        }
        if !self.tags.is_empty() {
            out.push_str("{\"section\":\"tags\"}\n");
            for tag_name in &self.tags {
                push(
                    &mut out,
                    &Tag {
                        tag_name: tag_name.clone(),
                    },
                )?;
            }
        }
        out.push_str(&self.conflicts);
        Source::parse(&out)?;
        Ok(out)
    }
}

fn push(out: &mut String, value: &impl Serialize) -> Result<(), FormatError> {
    out.push_str(
        &serde_json::to_string(value).map_err(|error| FormatError::new(1, error.to_string()))?,
    );
    out.push('\n');
    Ok(())
}
