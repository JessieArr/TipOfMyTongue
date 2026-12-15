//! Strict v1 JSONL reader and in-memory append operation.
mod graph;
mod model;

pub use model::*;

use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
};
use uuid::Uuid;

pub const VERSION: u32 = 1;

#[derive(Debug)]
pub struct FormatError {
    pub line: usize,
    message: String,
}

impl FormatError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for FormatError {}

#[derive(Debug)]
pub struct AuthoredRevision {
    pub line: usize,
    pub installation_id: Uuid,
    pub revision: Revision,
}

/// A validated source; heads include both live revisions and tombstones.
#[derive(Debug)]
pub struct Source {
    header: Header,
    sections: Vec<(Uuid, usize)>, // Installation ID and marker byte offset.
    revisions: Vec<AuthoredRevision>,
    heads: BTreeMap<Uuid, Vec<Uuid>>,
}

impl Source {
    pub fn parse(input: &str) -> Result<Self, FormatError> {
        let mut lines = input.split_inclusive('\n');
        let first = lines
            .next()
            .ok_or_else(|| FormatError::new(1, "missing source header"))?;
        check_line(first, 1)?;
        // Inspect the version before interpreting the rest of a future header.
        #[derive(Deserialize)]
        struct VersionProbe {
            record: String,
            version: u32,
        }
        let probe: VersionProbe = decode(first, 1)?;
        require(
            1,
            probe.record == "source",
            "first record must be a source header",
        )?;
        require(
            1,
            probe.version == VERSION,
            format!("unsupported source version {}", probe.version),
        )?;
        let Record::Source(header) = decode(first, 1)? else {
            return Err(FormatError::new(1, "first record must be a source header"));
        };
        validate_header(&header)?;

        let mut sections = Vec::new();
        let mut revisions = Vec::new();
        let mut offset = first.len();
        for (i, raw) in lines.enumerate() {
            let line = i + 2;
            check_line(raw, line)?;
            match decode(raw, line)? {
                Record::Source(_) => {
                    return Err(FormatError::new(line, "unexpected source header"));
                }
                Record::Installation { installation_id } => {
                    require(line, !installation_id.is_nil(), "nil installation ID")?;
                    require(
                        line,
                        sections
                            .last()
                            .is_none_or(|&(last, _)| last < installation_id),
                        "installation IDs must be unique and strictly increasing",
                    )?;
                    sections.push((installation_id, offset));
                }
                Record::Revision(revision) => {
                    let &(installation_id, _) = sections.last().ok_or_else(|| {
                        FormatError::new(line, "revision outside an installation section")
                    })?;
                    validate_revision(&revision, line)?;
                    revisions.push(AuthoredRevision {
                        line,
                        installation_id,
                        revision,
                    });
                }
            }
            offset += raw.len();
        }
        let heads = graph::validate(&revisions)?;
        Ok(Self {
            header,
            sections,
            revisions,
            heads,
        })
    }

    pub fn header(&self) -> &Header {
        &self.header
    }
    pub fn revisions(&self) -> &[AuthoredRevision] {
        &self.revisions
    }
    /// Current revision IDs per resource, sorted by UUID, with no inferred winner.
    pub fn heads(&self) -> &BTreeMap<Uuid, Vec<Uuid>> {
        &self.heads
    }
}

/// Append a revision to its writer's section (or insert a new section in UUID order).
/// All existing record bytes are preserved. This is not a filesystem write or a
/// stale-head check; callers must enforce mutation preconditions and write atomically.
pub fn append_revision(
    input: &str,
    installation_id: Uuid,
    revision: Revision,
) -> Result<String, FormatError> {
    let source = Source::parse(input)?;
    let index = source
        .sections
        .partition_point(|&(id, _)| id < installation_id);
    let exists = source
        .sections
        .get(index)
        .is_some_and(|&(id, _)| id == installation_id);
    let offset = source
        .sections
        .get(index + usize::from(exists))
        .map_or(input.len(), |&(_, start)| start);
    let (before, after) = input.split_at(offset);
    let line =
        before.bytes().filter(|&b| b == b'\n').count() + 1 + usize::from(!before.ends_with('\n'));
    let mut output = before.to_owned();
    if !output.ends_with('\n') {
        output.push('\n');
    }
    let encode = |record| {
        serde_json::to_string(&record).map_err(|error| FormatError::new(line, error.to_string()))
    };
    if !exists {
        output.push_str(&encode(Record::Installation { installation_id })?);
        output.push('\n');
    }
    output.push_str(&encode(Record::Revision(revision))?);
    output.push('\n');
    output.push_str(after);
    Source::parse(&output)?;
    Ok(output)
}

fn decode<'a, T: Deserialize<'a>>(raw: &'a str, line: usize) -> Result<T, FormatError> {
    serde_json::from_str(raw).map_err(|error| FormatError::new(line, error.to_string()))
}

fn check_line(raw: &str, line: usize) -> Result<(), FormatError> {
    let trimmed = raw.trim();
    if ["<<<<<<<", "|||||||", "=======", ">>>>>>>"]
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return Err(FormatError::new(line, "unresolved Git conflict marker"));
    }
    require(line, !trimmed.is_empty(), "blank line is not a record")
}

fn require(line: usize, valid: bool, message: impl Into<String>) -> Result<(), FormatError> {
    if valid {
        Ok(())
    } else {
        Err(FormatError::new(line, message))
    }
}

fn nonblank(text: &str) -> bool {
    !text.trim().is_empty()
}

fn validate_header(header: &Header) -> Result<(), FormatError> {
    require(1, !header.source_id.is_nil(), "nil source ID")?;
    require(1, nonblank(&header.identifier), "blank source identifier")?;
    let keys = &header.project_keys;
    if header.source_type == SourceType::MultiProject {
        require(
            1,
            keys.len() >= 2
                && keys.iter().all(|key| nonblank(key))
                && keys.iter().collect::<HashSet<_>>().len() == keys.len(),
            "multi-project requires at least two distinct, nonblank project keys",
        )
    } else {
        require(
            1,
            keys.is_empty(),
            "only multi-project sources may list project keys",
        )
    }
}

fn validate_revision(revision: &Revision, line: usize) -> Result<(), FormatError> {
    require(
        line,
        !revision.resource_id.is_nil() && !revision.revision_id.is_nil(),
        "nil resource or revision ID",
    )?;
    require(
        line,
        revision.parents.iter().all(|id| !id.is_nil())
            && revision.parents.iter().collect::<HashSet<_>>().len() == revision.parents.len(),
        "parents must be non-nil and unique",
    )?;
    match &revision.change {
        Change::Fact {
            assertion,
            tags,
            provenance,
            recorded_by,
        } => {
            require(line, nonblank(assertion), "blank fact assertion")?;
            require(line, tags.iter().all(|tag| nonblank(tag)), "blank tag")?;
            require(
                line,
                recorded_by.as_deref().is_none_or(nonblank),
                "blank recorded_by",
            )?;
            require(
                line,
                !provenance.is_empty(),
                "fact needs at least one provenance entry",
            )?;
            for entry in provenance {
                let valid = match entry {
                    Provenance::Person { name } => nonblank(name),
                    Provenance::Url { url } => nonblank(url),
                    Provenance::Code {
                        repository,
                        path,
                        commit,
                        class,
                        method,
                    } => {
                        nonblank(repository)
                            && nonblank(path)
                            && [commit, class, method]
                                .iter()
                                .all(|field| field.as_deref().is_none_or(nonblank))
                    }
                };
                require(line, valid, "blank provenance field")?;
            }
        }
        Change::Conflict {
            members,
            reason,
            status,
            resolution,
        } => {
            require(
                line,
                !members.is_empty()
                    && members.iter().collect::<HashSet<_>>().len() == members.len()
                    && members
                        .iter()
                        .all(|member| !member.source_id.is_nil() && !member.fact_id.is_nil()),
                "conflict needs distinct, non-nil member references",
            )?;
            require(line, nonblank(reason), "blank conflict reason")?;
            require(
                line,
                resolution
                    .as_deref()
                    .is_none_or(|note| *status == ConflictStatus::Resolved && nonblank(note)),
                "only resolved conflicts can have a nonblank resolution note",
            )?;
        }
        Change::Tombstone { .. } => require(
            line,
            !revision.parents.is_empty(),
            "a tombstone cannot create a resource",
        )?,
    }
    Ok(())
}
