use super::{Control, FetchTarget, undo::Addition};
use crate::{
    profile,
    state::{self, Id},
};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) enum ManualGroup {
    Existing(Id),
    New(String),
}

// Preview chooses the dialog. Let the user edit an HTTP(S) URL even when
// the download validator would reject it (for example, for a fragment).
pub(super) fn subscription_count(text: &str) -> usize {
    let mut count = 0;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((scheme, rest)) = line.split_once("://") else {
            return 0;
        };
        if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
            || rest.is_empty()
            || rest.contains(char::is_whitespace)
        {
            return 0;
        }
        count += 1;
    }
    count
}

impl Control {
    pub(super) async fn paste(
        &mut self,
        text: &str,
        destination: Option<ManualGroup>,
    ) -> Result<Value> {
        let mut urls = Vec::new();
        let mut links = Vec::new();
        let mut rejected = Vec::new();
        if destination.is_none() {
            ensure!(subscription_count(text) > 0, "expected subscription URLs");
        }
        // URLs inside structured data (including folded YAML scalars) are
        // configuration values. Only plain link lists can initiate downloads.
        let document = destination
            .as_ref()
            .and_then(|_| profile::parse_document(text));
        if document.is_none() {
            for (index, raw) in text.lines().enumerate() {
                let line = raw.trim();
                match state::subscription_url(line) {
                    Ok(_) => urls.push(line),
                    Err(_) if destination.is_some() => links.push(raw),
                    Err(error) if !line.is_empty() => rejected.push(profile::Rejection {
                        entry: index + 1,
                        reason: error.to_string(),
                        link: None,
                    }),
                    Err(_) => {}
                }
            }
        }
        let mut added = Addition::default();
        let group = match destination {
            None => None,
            Some(manual) => {
                let mut state = self.store.state.clone();
                let group = match manual {
                    ManualGroup::Existing(id) => {
                        state.require_manual_group(&id)?;
                        id
                    }
                    ManualGroup::New(name) => {
                        ensure!(!name.trim().is_empty(), "expected a group name");
                        let id = state.group(name);
                        added.group = Some(id.clone());
                        id
                    }
                };
                let parsed =
                    document.unwrap_or_else(|| profile::parse(links.join("\n").as_bytes()));
                rejected = parsed.rejected;
                state.profiles.extend(
                    parsed
                        .profiles
                        .into_iter()
                        .map(|profile| state::new_entry(group.clone(), None, profile)),
                );
                added.profiles = state.profiles[self.store.state.profiles.len()..]
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect();
                self.store.commit(state)?;
                self.changed("profiles").await;
                Some(group)
            }
        };
        let mut operations = Vec::new();
        let mut remaining = None;
        for url in urls {
            match self
                .start_fetch(FetchTarget::Add {
                    url: url.into(),
                    group: group.clone(),
                })
                .await
            {
                Ok(id) => operations.push(id),
                Err(error) => {
                    remaining = Some(error.to_string());
                    break;
                }
            }
        }
        added.pending.extend(&operations);
        self.history.added(added);
        let mut result = json!({"rejected":rejected,"operations":operations});
        if let Some(error) = remaining {
            result["remaining"] = Value::String(error);
        }
        Ok(result)
    }
}
