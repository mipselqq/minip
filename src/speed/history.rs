use super::{Progress, Status, estimate};
use crate::{
    adapter::{Core, select},
    state::{Entry, Id, Measurement, State},
};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, PartialEq, Serialize)]
pub(crate) struct Rank {
    pub profile: Id,
    pub place: f64,
    pub estimated_ms: f64,
    pub headers_us: u64,
    pub mbps: f64,
}

/// Measurements for one network and endpoint. A profile can have earlier
/// revisions and measurements from other adapters in the same archive.
pub(crate) struct History<'a> {
    state: &'a State,
    network: &'a str,
    by_profile: HashMap<&'a str, Vec<&'a Measurement>>,
}

impl<'a> History<'a> {
    pub fn new(state: &'a State, network: &'a str) -> Self {
        let mut by_profile = HashMap::<&str, Vec<_>>::new();
        for sample in &state.measurements {
            if sample.network == network && sample.endpoint == state.settings.speed_endpoint {
                by_profile.entry(&sample.profile).or_default().push(sample);
            }
        }
        Self {
            state,
            network,
            by_profile,
        }
    }

    pub fn get(&self, entry: &Entry, core: Core) -> Option<&'a Measurement> {
        self.current(entry, Some(core), None)
    }

    fn current(
        &self,
        entry: &Entry,
        core: Option<Core>,
        live: Option<&'a Status>,
    ) -> Option<&'a Measurement> {
        let saved = self.by_profile.get(entry.id.as_str());
        if saved.is_none() && !matches!(live, Some(Status::Confirmed { .. })) {
            return None;
        }
        let settings = &self.state.settings;
        let core = core.or_else(|| {
            select(&entry.profile, settings.preferred_core)
                .ok()
                .map(|choice| choice.core)
        })?;
        let revision = entry
            .profile
            .measurement_revision(settings.background_balancing);
        let matches = |sample: &Measurement| sample.core == core && sample.revision == revision;
        if let Some(Status::Confirmed { measurement }) = live
            && measurement.profile == entry.id
            && measurement.network == self.network
            && measurement.endpoint == settings.speed_endpoint
            && matches(measurement)
        {
            return Some(measurement);
        }
        let sample = saved?
            .iter()
            .rev()
            .copied()
            .find(|sample| matches(sample))?;
        match live {
            Some(Status::Failed { key, .. }) if key.matches(sample) => None,
            _ => Some(sample),
        }
    }

    pub fn ranks(
        &self,
        active: Option<(&str, Core)>,
        live: Option<&'a BTreeMap<Id, Progress>>,
    ) -> Vec<Rank> {
        let mut samples: Vec<_> = self
            .state
            .profiles
            .iter()
            .filter_map(|entry| {
                let status = live
                    .and_then(|outcomes| outcomes.get(&entry.id))
                    .map(|progress| &progress.status);
                // Staging a preferred adapter does not replace the running one.
                let core = active
                    .filter(|(id, _)| *id == entry.id)
                    .map(|(_, core)| core);
                let sample = self.current(entry, core, status)?;
                Some((estimate(sample), sample))
            })
            .collect();
        samples.sort_by_key(|(estimate, _)| *estimate);
        let mut ranks = Vec::new();
        let mut previous = 0;
        for group in samples.chunk_by(|(left, _), (right, _)| left == right) {
            let place = (2 * previous + group.len() + 1) as f64 / 2.0;
            for (estimate, sample) in group {
                ranks.push(Rank {
                    profile: sample.profile.clone(),
                    place,
                    estimated_ms: estimate.millis(),
                    headers_us: sample.headers_us,
                    mbps: 8.0 * sample.bytes as f64 / sample.body_us as f64,
                });
            }
            previous += group.len();
        }
        ranks
    }
}
