use super::{AuthoredRevision, FormatError, require};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use uuid::Uuid;

pub(super) fn validate(
    rows: &[AuthoredRevision],
) -> Result<BTreeMap<Uuid, Vec<Uuid>>, FormatError> {
    let mut by_id = HashMap::new();
    let mut resources_with_roots = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let rev = &row.revision;
        require(
            row.line,
            by_id.insert(rev.revision_id, i).is_none(),
            format!("duplicate revision ID {}", rev.revision_id),
        )?;
        if rev.parents.is_empty() {
            require(
                row.line,
                resources_with_roots.insert(rev.resource_id),
                format!("multiple roots for resource {}", rev.resource_id),
            )?;
            require(
                row.line,
                rev.created_at == rev.revised_at,
                "root creation and revision times must match",
            )?;
        }
    }

    let mut children = vec![Vec::new(); rows.len()];
    let mut incoming = Vec::with_capacity(rows.len());
    let mut ready = VecDeque::new();
    for (i, row) in rows.iter().enumerate() {
        let rev = &row.revision;
        incoming.push(rev.parents.len());
        if rev.parents.is_empty() {
            ready.push_back(i);
        }
        for parent_id in &rev.parents {
            let &p = by_id
                .get(parent_id)
                .ok_or_else(|| FormatError::new(row.line, format!("missing parent {parent_id}")))?;
            let parent = &rows[p].revision;
            require(
                row.line,
                parent.resource_id == rev.resource_id,
                format!("parent {parent_id} belongs to another resource"),
            )?;
            require(
                row.line,
                parent.change.resource_kind() == rev.change.resource_kind(),
                "resource kind changed",
            )?;
            require(
                row.line,
                parent.created_at == rev.created_at,
                "original creation time changed",
            )?;
            children[p].push(i);
        }
    }

    // Iterative topological traversal: a valid history may be very deep, and
    // records in earlier installation sections can refer to later sections.
    let mut heads = BTreeMap::<Uuid, Vec<Uuid>>::new();
    while let Some(i) = ready.pop_front() {
        if children[i].is_empty() {
            let rev = &rows[i].revision;
            heads
                .entry(rev.resource_id)
                .or_default()
                .push(rev.revision_id);
        }
        for &child in &children[i] {
            incoming[child] -= 1;
            if incoming[child] == 0 {
                ready.push_back(child);
            }
        }
    }
    if let Some(i) = incoming.iter().position(|&n| n != 0) {
        return Err(FormatError::new(
            rows[i].line,
            "cyclic revision ancestry (or descends from a cycle)",
        ));
    }
    for ids in heads.values_mut() {
        ids.sort_unstable();
    }
    Ok(heads)
}
