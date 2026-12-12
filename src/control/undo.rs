use super::Control;
use crate::{
    failure::Failure,
    state::{Entry, Group, Id, Measurement, Source, State},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Default)]
pub(super) struct History(VecDeque<Edit>);

enum Edit {
    Added(Addition),
    Removed(Removal),
    Reordered(Vec<Id>),
}

#[derive(Default)]
pub(super) struct Addition {
    pub group: Option<Id>,
    pub profiles: HashSet<Id>,
    pub pending: HashSet<u64>,
    pub sources: HashSet<Id>,
}

impl Addition {
    fn committed(&self) -> bool {
        self.group.is_some() || !self.profiles.is_empty() || !self.sources.is_empty()
    }

    fn empty(&self) -> bool {
        !self.committed() && self.pending.is_empty()
    }
}

// Store only the deleted rows. Restoring a whole State would roll back unrelated
// refreshes, settings, traffic and connection intent.
pub(super) struct Removal {
    groups: Vec<(usize, Group)>,
    sources: Vec<(usize, Source)>,
    profiles: Vec<(usize, Entry)>,
    measurements: Vec<Measurement>,
    outcomes: Vec<(Id, Value)>,
}

fn capture<T: Clone>(rows: &[T], selected: impl Fn(&T) -> bool) -> Vec<(usize, T)> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| selected(row))
        .map(|(index, row)| (index, row.clone()))
        .collect()
}

fn restore<T: Clone>(rows: &mut Vec<T>, saved: &[(usize, T)]) {
    if saved.is_empty() {
        return;
    }
    let mut existing = std::mem::take(rows).into_iter();
    rows.reserve(existing.len() + saved.len());
    for (index, row) in saved {
        rows.extend(existing.by_ref().take(index.saturating_sub(rows.len())));
        rows.push(row.clone());
    }
    rows.extend(existing);
}

impl Removal {
    pub fn capture(state: &State, sources: &HashSet<Id>, profiles: &HashSet<Id>) -> Self {
        Self {
            groups: capture(&state.groups, |g| {
                g.managed_by.as_ref().is_some_and(|id| sources.contains(id))
            }),
            sources: capture(&state.sources, |s| sources.contains(&s.id)),
            profiles: capture(&state.profiles, |p| profiles.contains(&p.id)),
            measurements: state
                .measurements
                .iter()
                .filter(|m| profiles.contains(&m.profile))
                .cloned()
                .collect(),
            outcomes: state
                .scan_outcomes
                .iter()
                .filter(|(id, _)| profiles.contains(*id))
                .map(|(id, value)| (id.clone(), value.clone()))
                .collect(),
        }
    }

    fn restore(&self, state: &mut State) {
        restore(&mut state.groups, &self.groups);
        restore(&mut state.sources, &self.sources);
        restore(&mut state.profiles, &self.profiles);
        state.measurements.extend_from_slice(&self.measurements);
        state.scan_outcomes.extend(self.outcomes.iter().cloned());
        let restored: HashSet<_> = self.sources.iter().map(|(_, source)| &source.id).collect();
        state.remove_profiles(|entry| {
            entry.missing_since_revision.is_some()
                && entry
                    .source
                    .as_ref()
                    .is_some_and(|id| restored.contains(id))
        });
    }
}

impl History {
    fn push(&mut self, edit: Edit) {
        if self.0.len() == 32 {
            self.0.pop_front();
        }
        self.0.push_back(edit);
    }

    pub fn added(&mut self, addition: Addition) {
        if !addition.empty() {
            self.push(Edit::Added(addition));
        }
    }

    pub fn removed(&mut self, removal: Removal) {
        self.push(Edit::Removed(removal));
    }

    pub fn reordered(&mut self, order: Vec<Id>) {
        self.push(Edit::Reordered(order));
    }

    // One paste may start several independent downloads. Keep their place in
    // command order even when they finish after a later edit.
    pub fn fetched(&mut self, operation: u64, source: Option<&Id>) {
        self.0.retain_mut(|edit| {
            if let Edit::Added(add) = edit
                && add.pending.remove(&operation)
            {
                add.sources.extend(source.cloned());
                return !add.empty();
            }
            true
        });
    }
}

impl Edit {
    fn revert(&self, state: &mut State) -> Result<HashSet<Id>> {
        let mut removed = HashSet::new();
        match self {
            Edit::Added(add) => {
                if !add.sources.is_empty() {
                    removed = state.remove_sources(&add.sources)?;
                }
                if !add.profiles.is_empty() {
                    removed.extend(state.remove_profiles(|entry| add.profiles.contains(&entry.id)));
                }
                if let Some(id) = &add.group {
                    ensure!(
                        !state.sources.iter().any(|s| &s.group == id)
                            && !state.profiles.iter().any(|p| &p.group == id),
                        "group is no longer empty"
                    );
                    state.groups.retain(|group| &group.id != id);
                }
            }
            Edit::Removed(deleted) => deleted.restore(state),
            Edit::Reordered(order) => {
                let positions: HashMap<_, _> =
                    order.iter().enumerate().map(|(i, id)| (id, i)).collect();
                state
                    .groups
                    .sort_by_key(|group| positions.get(&group.id).copied().unwrap_or(usize::MAX));
            }
        }
        Ok(removed)
    }
}

impl Control {
    pub(super) async fn undo(&mut self) -> Result<bool> {
        let Some(edit) = self.history.0.back() else {
            return Ok(false);
        };
        // An entirely pending import has no disk changes to reverse.
        let committed = !matches!(edit, Edit::Added(add) if !add.committed());
        if committed {
            let mut state = self.store.state.clone();
            let removed = edit.revert(&mut state)?;
            self.commit_profile_changes(state, removed).await?;
        }
        if let Some(Edit::Added(add)) = self.history.0.pop_back() {
            for id in add.pending {
                self.fetches.remove(&id);
                self.outcome(id, Err(Failure::cancelled())).await;
            }
            self.cancel_removed_sources(add.sources).await;
        }
        if committed {
            self.changed("groups").await;
        }
        Ok(true)
    }
}
