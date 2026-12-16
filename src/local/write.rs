use super::{Service, read_source, sync_parent};
use crate::format::{Change, Revision, Source, append_revision};
use std::{collections::BTreeSet, fs, io::Write, path::Path};
use tempfile::NamedTempFile;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("write not permitted")]
    Denied,
    #[error("source unavailable; reconcile and retry")]
    Unavailable,
    #[error("source changed externally; reconcile and retry")]
    ExternalChange,
    #[error("stale revision parents: a write must name exactly the current heads")]
    Stale,
    #[error("Tag {0:?} does not exist in this source. Create it before adding it to a fact.")]
    UnknownTag(String),
    #[error(transparent)]
    Invalid(#[from] crate::format::FormatError),
    #[error("file write failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("change was committed to the source, but post-write work failed: {0:#}")]
    Committed(anyhow::Error),
}

impl Service {
    /// Persist a revision under the local installation ID. The submitted parents
    /// are the mutation precondition, including all heads for a review/merge.
    pub fn write_revision(
        &self,
        client: &str,
        source_id: Uuid,
        revision: Revision,
    ) -> Result<(), WriteError> {
        let grants = self.config.clients.get(client).ok_or(WriteError::Denied)?;
        if !grants.write.contains(&source_id) {
            return Err(WriteError::Denied);
        }
        let mut slot = self.sources[&source_id]
            .lock()
            .expect("source mutex poisoned");
        let ready = slot.ready.as_ref().ok_or(WriteError::Unavailable)?;
        let current = read_source(&slot.path).map_err(|_| WriteError::ExternalChange)?;
        if current != ready.bytes {
            return Err(WriteError::ExternalChange);
        }
        let source = Source::parse(&current)?;
        let expected = source
            .heads()
            .get(&revision.resource_id)
            .map_or(&[][..], Vec::as_slice);
        let mut parents = revision.parents.clone();
        parents.sort_unstable();
        if parents != expected {
            return Err(WriteError::Stale);
        }

        if let Change::Conflict { members, .. } = &revision.change {
            let inherited: BTreeSet<_> = source
                .revisions()
                .iter()
                .filter_map(|row| {
                    if expected.contains(&row.revision.revision_id)
                        && let Change::Conflict { members, .. } = &row.revision.change
                    {
                        return Some(members);
                    }
                    None
                })
                .flatten()
                .collect();
            if members
                .iter()
                .any(|fact| !inherited.contains(fact) && !grants.read.contains(&fact.source_id))
            {
                return Err(WriteError::Denied);
            }
        }
        if let Change::Fact { tags, .. } = &revision.change
            && let Some(tag) = tags.iter().find(|tag| !source.flat.tags.contains(*tag))
        {
            return Err(WriteError::UnknownTag(tag.clone()));
        }
        let updated = append_revision(&current, self.installation_id, revision)?;
        slot.commit_source(&current, updated)
    }
}

impl super::Slot {
    pub(super) fn commit_source(
        &mut self,
        current: &str,
        updated: String,
    ) -> Result<(), WriteError> {
        let parsed = Source::parse(&updated)?;
        if let Err(error) = replace_if_unchanged(&self.path, current, &updated, || {}) {
            if matches!(error, WriteError::Committed(_)) {
                self.ready = None;
            }
            return Err(error);
        }
        self.install_index(updated, &parsed)
            .map_err(WriteError::Committed)
    }
}

fn replace_if_unchanged(
    path: &Path,
    expected: &str,
    updated: &str,
    before_check: impl FnOnce(),
) -> Result<(), WriteError> {
    let parent = path.parent().expect("source path has a parent");
    let mut temp = NamedTempFile::new_in(parent)?;
    let permissions = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata.permissions(),
        Ok(_) => return Err(WriteError::ExternalChange),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(WriteError::ExternalChange);
        }
        Err(error) => return Err(error.into()),
    };
    temp.as_file().set_permissions(permissions)?;
    temp.write_all(updated.as_bytes())?;
    temp.as_file().sync_all()?;
    before_check();
    if !read_source(path).is_ok_and(|bytes| bytes == expected) {
        return Err(WriteError::ExternalChange);
    }
    temp.persist(path).map_err(|error| error.error)?;
    sync_parent(parent).map_err(|error| WriteError::Committed(error.into()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_rechecks_source_after_preparing_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        fs::write(&path, "expected").unwrap();
        let result = replace_if_unchanged(&path, "expected", "ours", || {
            fs::write(&path, "external").unwrap()
        });
        assert!(matches!(result, Err(WriteError::ExternalChange)));
        assert_eq!(fs::read_to_string(path).unwrap(), "external");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_replace_leaves_existing_reader_on_old_inode() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        fs::write(&path, "original").unwrap();
        let mut reader = fs::File::open(&path).unwrap();
        replace_if_unchanged(&path, "original", "updated", || {}).unwrap();
        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        assert_eq!(old, "original");
        assert_eq!(fs::read_to_string(path).unwrap(), "updated");
    }
}
