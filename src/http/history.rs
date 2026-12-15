use chrono::{DateTime, Utc};
use serde::Serialize;
use std::{collections::VecDeque, time::SystemTime};

const LIMIT: usize = 100;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum QuerySource {
    Api,
    Mcp,
}

#[derive(Clone, Serialize)]
pub(super) struct Entry {
    prompt: String,
    result_count: usize,
    source: QuerySource,
    completed_at: DateTime<Utc>,
}

#[derive(Default)]
pub(super) struct QueryHistory(VecDeque<(String, Entry)>);

impl QueryHistory {
    pub(super) fn record(
        &mut self,
        client: String,
        prompt: String,
        result_count: usize,
        source: QuerySource,
    ) {
        if self.0.len() == LIMIT {
            self.0.pop_back();
        }
        self.0.push_front((
            client,
            Entry {
                prompt,
                result_count,
                source,
                completed_at: SystemTime::now().into(),
            },
        ));
    }

    pub(super) fn entries_for(&self, client: &str) -> Vec<Entry> {
        // Query text and even result counts may contain information from
        // sources the requesting profile cannot otherwise read.
        self.0
            .iter()
            .filter(|(owner, _)| owner == client)
            .map(|(_, entry)| entry.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_the_latest_hundred_across_profiles_without_sharing_entries() {
        let mut history = QueryHistory::default();
        for n in 0..=100 {
            history.record("mcp-client".into(), n.to_string(), n, QuerySource::Mcp);
        }
        history.record("other-client".into(), "private".into(), 0, QuerySource::Api);
        let entries = history.entries_for("mcp-client");
        assert_eq!(entries.len(), 99);
        assert_eq!(entries.first().unwrap().prompt, "100");
        assert_eq!(entries.last().unwrap().prompt, "2");
        assert_eq!(history.entries_for("other-client")[0].prompt, "private");
        assert!(history.entries_for("missing").is_empty());
    }
}
