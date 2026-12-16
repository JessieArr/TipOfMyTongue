//! Source-local tag registry shared by HTTP and MCP.
use super::{CatalogError, Service, WriteError, read_source};
use crate::format::{Source, Tag, valid_tag_name};
use chrono::{DateTime, Utc};
use std::time::SystemTime;
use uuid::Uuid;

pub enum TagMutation {
    Create(String),
    Rename { old: String, new: String },
    Delete(String),
}

impl Service {
    pub fn list_tags(&mut self, client: &str, source: Uuid) -> Result<Vec<Tag>, CatalogError> {
        let (source, _) = self.read_catalog(client, source)?;
        let flat = source.flat;
        Ok(flat
            .tags
            .into_iter()
            .map(|tag_name| Tag { tag_name })
            .collect())
    }

    pub fn get_tag(
        &mut self,
        client: &str,
        source: Uuid,
        tag_name: String,
    ) -> Result<Tag, CatalogError> {
        let (source, _) = self.read_catalog(client, source)?;
        let flat = source.flat;
        if !flat.tags.contains(&tag_name) {
            return Err(CatalogError::NotFound);
        }
        Ok(Tag { tag_name })
    }

    pub fn mutate_tag(
        &mut self,
        client: &str,
        source_id: Uuid,
        command: TagMutation,
    ) -> Result<Tag, CatalogError> {
        self.reconcile();
        if !self
            .config
            .clients
            .get(client)
            .is_some_and(|grants| grants.write.contains(&source_id))
        {
            return Err(CatalogError::Denied);
        }
        let slot = self
            .sources
            .get_mut(&source_id)
            .unwrap()
            .get_mut()
            .expect("source mutex poisoned");
        let ready = slot.ready.as_ref().ok_or(CatalogError::Unavailable)?;
        let current = read_source(&slot.path).map_err(|_| WriteError::ExternalChange)?;
        if current != ready.bytes {
            return Err(WriteError::ExternalChange.into());
        }
        let source = Source::parse(&current)?;
        let header = source.header().clone();
        let mut flat = source.flat;
        let check_name = |name: &str| {
            if valid_tag_name(name) {
                Ok(())
            } else {
                Err(CatalogError::Invalid(
                    "tag_name must be nonblank and contain no control characters",
                ))
            }
        };
        let tag_name = match command {
            TagMutation::Create(name) => {
                check_name(&name)?;
                if !flat.tags.insert(name.clone()) {
                    return Err(CatalogError::TagExists(name));
                }
                name
            }
            TagMutation::Rename { old, new } => {
                if !flat.tags.contains(&old) {
                    return Err(CatalogError::NotFound);
                }
                if old == new {
                    return Ok(Tag { tag_name: new });
                }
                check_name(&new)?;
                if !flat.tags.insert(new.clone()) {
                    return Err(CatalogError::TagExists(new));
                }
                flat.tags.remove(&old);
                let now: DateTime<Utc> = SystemTime::now().into();
                for (_, fact) in &mut flat.facts {
                    for tag in &mut fact.tags {
                        if *tag == old {
                            tag.clone_from(&new);
                            fact.updated = now;
                        }
                    }
                }
                new
            }
            TagMutation::Delete(name) => {
                if !flat.tags.remove(&name) {
                    return Err(CatalogError::NotFound);
                }
                if flat.facts.iter().any(|(_, fact)| fact.tags.contains(&name)) {
                    return Err(CatalogError::TagInUse(name));
                }
                name
            }
        };
        let updated = flat.encode(header)?;
        match slot.commit_source(&current, updated) {
            Ok(()) => Ok(Tag { tag_name }),
            Err(WriteError::Committed(error)) => Err(CatalogError::TagCommitted(error)),
            Err(error) => Err(error.into()),
        }
    }
}
