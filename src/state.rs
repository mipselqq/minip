use crate::{
    adapter::{Core, select},
    profile::{Import, Profile, Rejection},
    routing::{self, Document, Matcher, Policy, Rulesets},
};
use anyhow::{Context, Result, bail, ensure};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use url::Url;

pub const MAX_STATE_BYTES: u64 = 128 * 1024 * 1024;
pub const SCHEMA: u32 = 2;

pub type Id = String;

pub fn new_id() -> Id {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Proxy,
    Tun,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Modes {
    pub proxy: bool,
    pub tun: bool,
}

impl Modes {
    pub fn enabled(self) -> bool {
        self.proxy || self.tun
    }
}

impl From<Mode> for Modes {
    fn from(mode: Mode) -> Self {
        Self {
            proxy: matches!(mode, Mode::Proxy),
            tun: matches!(mode, Mode::Tun),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "SavedIntent")]
pub struct Intent {
    pub selected: Option<Id>,
    pub requested: bool,
    pub modes: Modes,
}

impl Intent {
    pub fn clear_removed_profile(&mut self, removed: &HashSet<Id>) {
        if self
            .selected
            .as_ref()
            .is_some_and(|id| removed.contains(id))
        {
            self.selected = None;
            self.requested = false;
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedIntent {
    Current(CurrentIntent),
    Legacy(LegacyIntent),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentIntent {
    selected: Option<Id>,
    requested: bool,
    modes: Modes,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyIntent {
    selected: Option<Id>,
    requested: bool,
    mode: Mode,
}

impl From<SavedIntent> for Intent {
    fn from(intent: SavedIntent) -> Self {
        match intent {
            SavedIntent::Current(value) => Self {
                selected: value.selected,
                requested: value.requested,
                modes: value.modes,
            },
            SavedIntent::Legacy(value) => {
                let modes = if value.selected.is_some()
                    || value.requested
                    || matches!(value.mode, Mode::Tun)
                {
                    value.mode.into()
                } else {
                    Modes::default()
                };
                Self {
                    selected: value.selected,
                    requested: value.requested,
                    modes,
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    pub url: String,
    pub expect: Expect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Expect {
    Ip,
    JsonIp(String),
    ExactBody(String),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Identity {
    pub preset: IdentityPreset,
    pub custom_user_agent: String,
    pub device_headers: bool,
    pub hwid: String,
    pub model: String,
    pub os: String,
    pub os_version: String,
    pub http: HttpVersion,
    pub tls: TlsVersion,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityPreset {
    #[default]
    HappLinux,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HttpVersion {
    #[default]
    Auto,
    Http1,
    Http2,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsVersion {
    #[default]
    Auto,
    Tls12,
    Tls13,
}

impl Default for Identity {
    fn default() -> Self {
        Self {
            preset: IdentityPreset::HappLinux,
            custom_user_agent: String::new(),
            device_headers: true,
            hwid: new_id(),
            model: "Desktop".into(),
            os: "Linux".into(),
            os_version: std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .map(|os| os.trim().to_owned())
                .unwrap_or_else(|_| "Linux".into()),
            http: HttpVersion::Auto,
            tls: TlsVersion::Auto,
        }
    }
}

impl Identity {
    pub fn user_agent(&self, day: u32) -> &str {
        match (self.preset, day % 2) {
            (IdentityPreset::Custom, _) => &self.custom_user_agent,
            (IdentityPreset::HappLinux, 0) => "Happ/4.8.3/Linux/2611171047614",
            (IdentityPreset::HappLinux, _) => "Happ/4.8.3/Linux/2611171047514",
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct DeadlineMultipliers {
    pub headers: f64,
    pub body: f64,
}

impl Default for DeadlineMultipliers {
    fn default() -> Self {
        Self {
            headers: 2.0,
            body: 2.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub preferred_core: Core,
    pub background_balancing: bool,
    pub probes: Vec<Probe>,
    pub refresh_parallelism: usize,
    pub auto_refresh: bool,
    pub refresh_interval_secs: u64,
    pub honor_source_interval: bool,
    pub auto_refresh_rulesets: bool,
    pub ruleset_refresh_interval_secs: u64,
    pub identity: Identity,
    pub autostart: bool,
    pub speed_endpoint: String,
    pub deadline_multipliers: DeadlineMultipliers,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preferred_core: Core::default(),
            background_balancing: false,
            probes: vec![
                Probe {
                    url: "https://api64.ipify.org/".into(),
                    expect: Expect::Ip,
                },
                Probe {
                    url: "https://api.ipify.org/?format=json".into(),
                    expect: Expect::JsonIp("ip".into()),
                },
            ],
            refresh_parallelism: 20,
            auto_refresh: false,
            refresh_interval_secs: 3600,
            honor_source_interval: true,
            auto_refresh_rulesets: false,
            ruleset_refresh_interval_secs: 3600,
            identity: Identity::default(),
            autostart: false,
            speed_endpoint: "https://speed.cloudflare.com/__down".into(),
            deadline_multipliers: DeadlineMultipliers::default(),
        }
    }
}

impl Settings {
    pub const MAX_REFRESH_PARALLELISM: usize = 64;

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.probes.is_empty() && self.probes.len() <= 16,
            "provide 1–16 verification services"
        );
        for probe in &self.probes {
            https_url(&probe.url)?;
            match &probe.expect {
                Expect::JsonIp(field) | Expect::ExactBody(field) => ensure!(
                    !field.is_empty() && field.len() <= 4096,
                    "invalid response expectation"
                ),
                Expect::Ip => {}
            }
        }
        https_url(&self.speed_endpoint)?;
        ensure!(
            [
                self.deadline_multipliers.headers,
                self.deadline_multipliers.body
            ]
            .into_iter()
            .all(|value| (1.0..=100.0).contains(&value)),
            "deadline multipliers must be between 1 and 100"
        );
        ensure!(
            (1..=Self::MAX_REFRESH_PARALLELISM).contains(&self.refresh_parallelism),
            "refresh parallelism must be between 1 and {}",
            Self::MAX_REFRESH_PARALLELISM
        );
        ensure!(
            (60..=31_536_000).contains(&self.refresh_interval_secs),
            "invalid refresh interval"
        );
        ensure!(
            (60..=31_536_000).contains(&self.ruleset_refresh_interval_secs),
            "invalid ruleset refresh interval"
        );
        for value in [
            self.identity.user_agent(1),
            &self.identity.hwid,
            &self.identity.model,
            &self.identity.os,
            &self.identity.os_version,
        ] {
            ensure!(
                value.len() <= 1024 && reqwest::header::HeaderValue::from_str(value).is_ok(),
                "invalid subscription header"
            );
        }
        Ok(())
    }
}

pub fn subscription_url(input: &str) -> Result<Url> {
    let url = Url::parse(input).map_err(|_| anyhow::anyhow!("invalid URL"))?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host().is_some(),
        "expected an HTTP(S) URL"
    );
    ensure!(url.fragment().is_none(), "URL fragments are unsupported");
    Ok(url)
}

pub fn https_url(input: &str) -> Result<Url> {
    let url = subscription_url(input)?;
    ensure!(
        url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
        "expected an HTTPS URL without userinfo"
    );
    Ok(url)
}

fn subscription_group_name(url: &Url) -> String {
    let host = url.host_str().expect("validated hostname");
    let github_repository = || {
        let mut path = url.path_segments()?;
        let owner = path.next()?;
        let repository = path.next()?;
        let kind = path.next()?;
        match host {
            "raw.githubusercontent.com" if !kind.is_empty() => {}
            "github.com" | "www.github.com" if matches!(kind, "raw" | "blob") => {}
            "github.com" | "www.github.com" if kind == "releases" && path.next()? == "download" => {
            }
            _ => return None,
        }
        if !path.next().is_some_and(|part| !part.is_empty()) {
            return None;
        }
        let owner = percent_encoding::percent_decode_str(owner)
            .decode_utf8()
            .ok()?;
        let repository = percent_encoding::percent_decode_str(repository)
            .decode_utf8()
            .ok()?;
        if owner.is_empty()
            || repository.is_empty()
            || !owner
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
            || !repository
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
        {
            return None;
        }
        Some(format!("{owner}/{repository}"))
    };
    github_repository().unwrap_or_else(|| host.to_owned())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Group {
    pub id: Id,
    pub name: String,
    pub managed_by: Option<Id>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Source {
    pub id: Id,
    pub group: Id,
    pub url: String,
    pub automatic: bool,
    pub last_refresh: Option<i64>,
    pub advertised_interval_secs: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: Id,
    pub group: Id,
    pub source: Option<Id>,
    pub profile: Profile,
    pub missing_since_revision: Option<u64>,
    pub failover_attempted: bool,
    #[serde(default)]
    pub rx: u64,
    #[serde(default)]
    pub tx: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Routing {
    pub id: Id,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Measurement {
    pub profile: Id,
    pub revision: String,
    pub core: Core,
    pub endpoint: String,
    pub network: String,
    pub headers_us: u64,
    pub body_us: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScanCoverage {
    pub total: usize,
    pub attempted: usize,
    pub confirmed: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
    pub stop: String,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub schema: u32,
    pub revision: u64,
    pub settings: Settings,
    pub intent: Intent,
    pub routing: Id,
    pub rules: Vec<Routing>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) rulesets: Rulesets,
    pub groups: Vec<Group>,
    pub sources: Vec<Source>,
    pub profiles: Vec<Entry>,
    pub measurements: Vec<Measurement>,
    pub scan_coverage: Option<ScanCoverage>,
    #[serde(default)]
    pub scan_outcomes: BTreeMap<Id, serde_json::Value>,
    pub ui: serde_json::Value,
    pub assets: BTreeMap<String, Vec<u8>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            revision: 0,
            settings: Settings::default(),
            intent: Intent::default(),
            routing: routing::DEFAULT_ROUTE.into(),
            rules: Vec::new(),
            rulesets: Rulesets::new(),
            groups: Vec::new(),
            sources: Vec::new(),
            profiles: Vec::new(),
            measurements: Vec::new(),
            scan_coverage: None,
            scan_outcomes: BTreeMap::new(),
            ui: serde_json::Value::Null,
            assets: BTreeMap::new(),
        }
    }
}

impl State {
    pub fn policy(&self, id: &str) -> Result<Policy> {
        Ok(self.routing_document(id)?.resolve(&self.rulesets)?)
    }

    pub(crate) fn routing_document(&self, id: &str) -> Result<Document> {
        let text = routing::builtin(id)
            .map(|rule| rule.text)
            .or_else(|| {
                self.rules
                    .iter()
                    .find(|rule| rule.id == id)
                    .map(|rule| rule.text.as_str())
            })
            .context("unknown routing profile")?;
        Ok(Document::parse(text)?)
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.profiles.iter().find(|entry| entry.id == id)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema == SCHEMA, "unsupported state archive schema");
        self.settings.validate()?;
        self.routing_document(&self.routing)?;
        let mut ids = HashSet::new();
        for rule in &self.rules {
            ensure!(
                !rule.id.is_empty() && routing::builtin(&rule.id).is_none() && ids.insert(&rule.id),
                "invalid routing ID"
            );
            Document::parse(&rule.text)?;
        }
        for (url, ruleset) in &self.rulesets {
            ensure!(
                crate::routing::ruleset_url(url).is_ok_and(|parsed| parsed.as_str() == url),
                "invalid cached ruleset URL"
            );
            for rule in &ruleset.rules {
                let text = rule.to_rule();
                let (kind, value) = text.split_once(':').expect("serialized matcher");
                ensure!(
                    Matcher::parse(kind, value).is_ok_and(|parsed| parsed == *rule),
                    "invalid cached ruleset match"
                );
            }
        }
        ids.clear();
        let groups: BTreeMap<_, _> = self.groups.iter().map(|group| (&group.id, group)).collect();
        let sources: BTreeMap<_, _> = self
            .sources
            .iter()
            .map(|source| (&source.id, source))
            .collect();
        ensure!(
            groups.len() == self.groups.len() && sources.len() == self.sources.len(),
            "duplicate group or source ID"
        );
        for group in &self.groups {
            if let Some(id) = &group.managed_by {
                ensure!(
                    sources
                        .get(id)
                        .is_some_and(|source| source.group == group.id),
                    "invalid source owner"
                );
            }
        }
        for source in &self.sources {
            subscription_url(&source.url)?;
            ensure!(
                groups.get(&source.group).is_some_and(|group| group
                    .managed_by
                    .as_ref()
                    .is_none_or(|id| id == &source.id)),
                "invalid source group"
            );
            ensure!(
                source
                    .advertised_interval_secs
                    .is_none_or(|value| (60..=31_536_000).contains(&value)),
                "invalid advertised interval"
            );
        }
        for entry in &self.profiles {
            ensure!(
                !entry.id.is_empty() && ids.insert(&entry.id),
                "invalid profile ID"
            );
            let group = groups.get(&entry.group).context("unknown profile group")?;
            if let Some(source) = &entry.source {
                ensure!(
                    sources
                        .get(source)
                        .is_some_and(|source| source.group == entry.group),
                    "invalid profile owner"
                );
            }
            ensure!(
                group
                    .managed_by
                    .as_ref()
                    .is_none_or(|id| Some(id) == entry.source.as_ref()),
                "manual entry in a subscription group"
            );
            ensure!(
                entry
                    .missing_since_revision
                    .is_none_or(|revision| entry.source.is_some() && revision <= self.revision),
                "invalid disappearance revision"
            );
            select(&entry.profile, self.settings.preferred_core).map_err(anyhow::Error::msg)?;
        }
        ensure!(
            self.intent
                .selected
                .as_ref()
                .is_none_or(|id| ids.contains(id))
                && (!self.intent.requested
                    || (self.intent.selected.is_some() && self.intent.modes.enabled())),
            "invalid connection intent"
        );
        let mut sample_keys = HashSet::new();
        for sample in &self.measurements {
            ensure!(
                sample_keys.insert(sample.key()),
                "duplicate measurement key"
            );
            ensure!(
                sample.body_us != 0 && sample.bytes != 0,
                "invalid measurement"
            );
            https_url(&sample.endpoint)?;
        }
        Ok(())
    }

    pub fn group(&mut self, name: String) -> Id {
        let id = new_id();
        self.groups.push(Group {
            id: id.clone(),
            name,
            managed_by: None,
        });
        id
    }

    pub(crate) fn require_manual_group(&self, id: &str) -> Result<()> {
        ensure!(
            self.groups
                .iter()
                .any(|entry| entry.id == id && entry.managed_by.is_none()),
            "expected a manual group"
        );
        Ok(())
    }

    pub fn add_source(&mut self, url: String, group: Option<Id>) -> Result<Id> {
        let parsed = subscription_url(&url)?;
        let id = new_id();
        let group = if let Some(group) = group {
            self.require_manual_group(&group)?;
            group
        } else {
            let group = self.group(subscription_group_name(&parsed));
            self.groups.last_mut().expect("created group").managed_by = Some(id.clone());
            group
        };
        self.sources.push(Source {
            id: id.clone(),
            group,
            url,
            automatic: true,
            last_refresh: None,
            advertised_interval_secs: None,
        });
        Ok(id)
    }

    pub fn remove_sources(&mut self, ids: &HashSet<Id>) -> Result<HashSet<Id>> {
        ensure!(!ids.is_empty(), "expected subscription sources");
        ensure!(
            self.sources
                .iter()
                .filter(|source| ids.contains(&source.id))
                .count()
                == ids.len(),
            "unknown subscription source"
        );
        let selected = |id: &Option<Id>| id.as_ref().is_some_and(|id| ids.contains(id));
        self.sources.retain(|source| !ids.contains(&source.id));
        self.groups.retain(|group| !selected(&group.managed_by));
        Ok(self.remove_profiles(|entry| selected(&entry.source)))
    }

    pub fn remove_profiles(&mut self, mut remove: impl FnMut(&Entry) -> bool) -> HashSet<Id> {
        let mut removed = HashSet::new();
        self.profiles.retain(|entry| {
            if remove(entry) {
                removed.insert(entry.id.clone());
                false
            } else {
                true
            }
        });
        if !removed.is_empty() {
            self.measurements
                .retain(|sample| !removed.contains(&sample.profile));
            self.scan_outcomes
                .retain(|profile, _| !removed.contains(profile));
            self.intent.clear_removed_profile(&removed);
        }
        removed
    }

    pub(crate) fn remove_inactive_missing_profiles(&mut self) -> HashSet<Id> {
        let retained = self
            .intent
            .selected
            .clone()
            .filter(|_| self.intent.requested);
        self.remove_profiles(|entry| {
            entry.missing_since_revision.is_some() && retained.as_ref() != Some(&entry.id)
        })
    }

    pub(crate) fn publish_source(
        &mut self,
        id: &str,
        import: Import,
        now: i64,
        interval: Option<u64>,
        retained: Option<&str>,
    ) -> Result<(Vec<Rejection>, HashSet<Id>)> {
        ensure!(
            import.recognized && (!import.profiles.is_empty() || import.rejected.is_empty()),
            "subscription contained no usable entries"
        );
        let source = self
            .sources
            .iter_mut()
            .find(|source| source.id == id)
            .context("unknown subscription source")?;
        source.last_refresh = Some(now);
        source.advertised_interval_secs = interval;
        let mut available = BTreeMap::<_, Vec<usize>>::new();
        for (index, entry) in self.profiles.iter().enumerate().rev() {
            if entry.source.as_deref() == Some(id) {
                available
                    .entry(entry.profile.revision())
                    .or_default()
                    .push(index);
            }
        }
        let matches: Vec<_> = import
            .profiles
            .iter()
            .map(|profile| available.get_mut(&profile.revision()).and_then(Vec::pop))
            .collect();
        let mut imported: HashSet<_> = matches.iter().filter_map(|index| *index).collect();
        let mut previous = BTreeMap::<_, Vec<_>>::new();
        for (index, entry) in self.profiles.iter().enumerate() {
            if entry.source.as_deref() == Some(id)
                && !imported.contains(&index)
                && let Some(key) = entry.profile.source_identity()
            {
                previous.entry(key).or_default().push(index);
            }
        }
        let mut incoming = BTreeMap::<_, usize>::new();
        for (index, profile) in matches.iter().zip(&import.profiles) {
            if index.is_none()
                && let Some(key) = profile.source_identity()
            {
                *incoming.entry(key).or_default() += 1;
            }
        }
        for (profile, exact) in import.profiles.into_iter().zip(matches) {
            let index = exact.or_else(|| {
                let key = profile.source_identity()?;
                if incoming.get(&key) != Some(&1) {
                    return None;
                }
                let candidates = previous.get(&key)?;
                (candidates.len() == 1).then(|| candidates[0])
            });
            if let Some(index) = index {
                let entry = &mut self.profiles[index];
                entry.profile = profile;
                entry.missing_since_revision = None;
                entry.failover_attempted = false;
                imported.insert(index);
            } else {
                imported.insert(self.profiles.len());
                self.profiles
                    .push(new_entry(source.group.clone(), Some(id.into()), profile));
            }
        }
        let mut omitted = HashSet::new();
        for (index, entry) in self.profiles.iter_mut().enumerate() {
            if entry.source.as_deref() != Some(id) || imported.contains(&index) {
                continue;
            }
            if retained == Some(entry.id.as_str()) {
                entry
                    .missing_since_revision
                    .get_or_insert(self.revision.saturating_add(1));
            } else {
                omitted.insert(entry.id.clone());
            }
        }
        let removed = if omitted.is_empty() {
            omitted
        } else {
            self.remove_profiles(|entry| omitted.contains(&entry.id))
        };
        Ok((import.rejected, removed))
    }
}

pub fn new_entry(group: Id, source: Option<Id>, profile: Profile) -> Entry {
    Entry {
        id: new_id(),
        group,
        source,
        profile,
        missing_since_revision: None,
        failover_attempted: false,
        rx: 0,
        tx: 0,
    }
}

pub struct Store {
    path: PathBuf,
    _lock: Flock<File>,
    pub state: State,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        ensure!(
            dir.symlink_metadata()?.file_type().is_dir(),
            "expected a state directory"
        );
        ensure!(
            dir.metadata()?.permissions().mode() & 0o077 == 0,
            "state directory must be private"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("backend.lock"))?;
        let lock = Flock::lock(lock, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, _)| anyhow::anyhow!("application state is already in use"))?;
        let path = dir.join("state.json");
        let state = match File::open(&path) {
            Ok(file) => read_file(file)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let state = State::default();
                publish(prepare_write(&path, &state)?, &path)?;
                state
            }
            Err(error) => return Err(error.into()),
        };
        let mut store = Self {
            path,
            _lock: lock,
            state,
        };
        if !store.state.remove_inactive_missing_profiles().is_empty() {
            store.commit(store.state.clone())?;
        }
        Ok(store)
    }

    pub fn validate_archive_destination(&self, path: &Path) -> Result<()> {
        let root = self
            .path
            .parent()
            .context("missing state directory")?
            .canonicalize()?;
        let parent = path
            .parent()
            .context("missing archive directory")?
            .canonicalize()?;
        ensure!(
            !parent.starts_with(root),
            "archive destination is inside the application's state directory"
        );
        ensure!(path.file_name().is_some(), "expected an archive file name");
        Ok(())
    }

    pub fn commit(&mut self, mut state: State) -> Result<()> {
        state.revision = state
            .revision
            .max(self.state.revision)
            .checked_add(1)
            .context("state revision exhausted")?;
        publish(prepare_write(&self.path, &state)?, &self.path)?;
        self.state = state;
        Ok(())
    }
}

pub fn read_archive(path: &Path) -> Result<State> {
    let file = File::open(path)?;
    let mut state = read_file(file)?;
    state.remove_inactive_missing_profiles();
    Ok(state)
}

fn read_file(file: File) -> Result<State> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_STATE_BYTES,
        "invalid state file size or type"
    );
    let mut state: State = serde_json::from_reader(BufReader::new(file))
        .map_err(|_| anyhow::anyhow!("invalid or incomplete state archive"))?;
    if !matches!(state.schema, 1 | SCHEMA) {
        bail!("unsupported state archive schema");
    }
    state.schema = SCHEMA;
    state.validate()?;
    Ok(state)
}

pub fn prepare_write(path: &Path, state: &State) -> Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    {
        let mut writer = BufWriter::new(file.as_file_mut());
        serde_json::to_writer(&mut writer, state)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    ensure!(
        file.as_file().metadata()?.len() <= MAX_STATE_BYTES,
        "state exceeds the archive size limit"
    );
    file.as_file().sync_all()?;
    Ok(file)
}

pub fn publish(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    file.persist(path)?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // The rename is the commit point. A directory fsync failure cannot undo publication.
    let _ = File::open(parent).and_then(|dir| dir.sync_all());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::parse;

    #[test]
    fn refresh_parallelism_defaults_for_older_settings_and_validates() {
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.refresh_parallelism, 20);
        for value in [
            0,
            1,
            Settings::MAX_REFRESH_PARALLELISM,
            Settings::MAX_REFRESH_PARALLELISM + 1,
        ] {
            settings.refresh_parallelism = value;
            assert_eq!(
                settings.validate().is_ok(),
                matches!(value, 1 | Settings::MAX_REFRESH_PARALLELISM)
            );
        }
    }

    #[test]
    fn ruleset_refresh_interval_defaults_for_older_settings_and_validates() {
        let legacy: Settings = serde_json::from_str(r#"{"auto_refresh_rulesets":true}"#).unwrap();
        assert!(legacy.auto_refresh_rulesets);
        assert_eq!(legacy.ruleset_refresh_interval_secs, 3600);

        let custom: Settings =
            serde_json::from_str(r#"{"ruleset_refresh_interval_secs":7200}"#).unwrap();
        custom.validate().unwrap();
        let restored: Settings =
            serde_json::from_value(serde_json::to_value(custom).unwrap()).unwrap();
        assert_eq!(restored.ruleset_refresh_interval_secs, 7200);
        assert_eq!(restored.refresh_interval_secs, 3600);
        for value in [59, 31_536_001] {
            let invalid = Settings {
                ruleset_refresh_interval_secs: value,
                ..Settings::default()
            };
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn deadline_multipliers_default_validate_and_round_trip_independently() {
        let defaults: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.deadline_multipliers.headers, 2.0);
        assert_eq!(defaults.deadline_multipliers.body, 2.0);

        let mut settings: Settings =
            serde_json::from_str(r#"{"deadline_multipliers":{"headers":1.5}}"#).unwrap();
        assert_eq!(settings.deadline_multipliers.body, 2.0);
        settings.deadline_multipliers.body = 2.5;
        settings.validate().unwrap();
        let reloaded: Settings =
            serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        assert_eq!(reloaded.deadline_multipliers.headers, 1.5);
        assert_eq!(reloaded.deadline_multipliers.body, 2.5);

        let invalid: Settings =
            serde_json::from_str(r#"{"deadline_multipliers":{"body":0}}"#).unwrap();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn new_github_subscription_groups_use_repository_names() {
        let mut state = State::default();
        let existing = state.group("raw.githubusercontent.com".into());
        for (url, name) in [
            (
                "https://raw.githubusercontent.com/mipselqq/abcd/refs/heads/main/list.txt?download=1",
                "mipselqq/abcd",
            ),
            (
                "https://github.com/mipselqq/a%62cd/raw/main/list.txt",
                "mipselqq/abcd",
            ),
            (
                "https://github.com/mipselqq/abcd/releases/download/v1/list.txt",
                "mipselqq/abcd",
            ),
            ("https://github.com/topics/subscriptions", "github.com"),
            (
                "https://raw.githubusercontent.com.example/mipselqq/abcd/main/list.txt",
                "raw.githubusercontent.com.example",
            ),
        ] {
            let id = state.add_source(url.into(), None).unwrap();
            let group = state.groups.last().unwrap();
            assert_eq!(group.name, name);
            assert_eq!(group.managed_by.as_ref(), Some(&id));
        }
        state
            .add_source(
                "https://raw.githubusercontent.com/example/repo/main/list.txt".into(),
                Some(existing),
            )
            .unwrap();
        assert_eq!(state.groups[0].name, "raw.githubusercontent.com");
    }

    #[test]
    fn legacy_state_migrates_connection_intent_and_preserves_explicit_choices() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("state");
        let mut state = Store::open(&dir).unwrap().state;
        let group = state.group("Manual".into());
        let profile = parse(b"socks5://127.0.0.1:1080").profiles.remove(0);
        let entry = new_entry(group, None, profile);
        let id = entry.id.clone();
        state.profiles.push(entry);
        let mut legacy = serde_json::to_value(state).unwrap();
        legacy["schema"] = 1.into();
        for (selected, requested, mode, modes) in [
            (None, false, "proxy", Modes::default()),
            (Some(&id), false, "proxy", Mode::Proxy.into()),
            (Some(&id), true, "proxy", Mode::Proxy.into()),
            (Some(&id), true, "tun", Mode::Tun.into()),
            (Some(&id), false, "tun", Mode::Tun.into()),
            (None, false, "tun", Mode::Tun.into()),
        ] {
            legacy["intent"] =
                serde_json::json!({"selected":selected,"requested":requested,"mode":mode});
            let path = dir.join("state.json");
            fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
            let expected = Intent {
                selected: selected.cloned(),
                requested,
                modes,
            };
            assert_eq!(Store::open(&dir).unwrap().state.intent, expected);
            let archive = read_archive(&path).unwrap();
            assert_eq!(archive.schema, SCHEMA);
            assert_eq!(archive.intent, expected);
        }
    }

    #[test]
    fn removing_one_subscription_preserves_the_manual_group_and_other_entries() {
        let mut state = State::default();
        let group = state.group("Manual".into());
        let manual = parse(b"socks5://127.0.0.1:1080#manual").profiles.remove(0);
        state.profiles.push(new_entry(group.clone(), None, manual));
        let a = state
            .add_source("https://example.test/a".into(), Some(group.clone()))
            .unwrap();
        let b = state
            .add_source("https://example.test/b".into(), Some(group.clone()))
            .unwrap();
        state
            .publish_source(&a, parse(b"socks5://127.0.0.1:1081#a"), 0, None, None)
            .unwrap();
        state
            .publish_source(&b, parse(b"socks5://127.0.0.1:1082#b"), 0, None, None)
            .unwrap();
        let profile = state.profiles[1].id.clone();
        state.intent.selected = Some(state.profiles[0].id.clone());

        let ids = HashSet::from([a]);
        assert_eq!(
            state.remove_sources(&ids).unwrap(),
            HashSet::from([profile])
        );
        assert_eq!(state.groups[0].id, group);
        assert_eq!(state.sources[0].id, b);
        assert_eq!(state.profiles.len(), 2);
        assert!(state.profiles[0].source.is_none());
        assert_eq!(state.profiles[1].source.as_ref(), Some(&b));
        assert_eq!(state.intent.selected.as_ref(), Some(&state.profiles[0].id));
        assert!(state.remove_sources(&ids).is_err());
        state.validate().unwrap();
    }

    #[test]
    fn refresh_retains_only_the_active_missing_entry_and_clears_its_mark_on_return() {
        let mut state = State::default();
        let group = state.group("Manual".into());
        let a = state
            .add_source("https://example.test/a".into(), Some(group.clone()))
            .unwrap();
        let b = state
            .add_source("https://example.test/b".into(), Some(group))
            .unwrap();
        let first = b"socks5://127.0.0.1:1080#first";
        state
            .publish_source(
                &a,
                parse(b"socks5://127.0.0.1:1080#first\nsocks5://127.0.0.1:1081#inactive"),
                1,
                None,
                None,
            )
            .unwrap();
        state
            .publish_source(
                &b,
                parse(b"socks5://127.0.0.1:1082#other_source"),
                1,
                None,
                None,
            )
            .unwrap();
        let id = state.profiles[0].id.clone();
        let inactive = state.profiles[1].id.clone();
        let other = state.profiles[2].id.clone();
        state
            .scan_outcomes
            .insert(inactive.clone(), serde_json::Value::Null);
        assert!(
            state
                .publish_source(&a, parse(b"<html>failure</html>"), 2, None, Some(&id))
                .is_err()
        );
        assert!(
            state
                .profiles
                .iter()
                .all(|entry| entry.missing_since_revision.is_none())
        );
        let (_, removed) = state
            .publish_source(&a, parse(b"[]"), 3, None, Some(&id))
            .unwrap();
        assert_eq!(removed, HashSet::from([inactive.clone()]));
        assert!(!state.scan_outcomes.contains_key(&inactive));
        assert_eq!(state.entry(&id).unwrap().missing_since_revision, Some(1));
        assert_eq!(state.entry(&other).unwrap().missing_since_revision, None);
        state
            .publish_source(&a, parse(first), 4, None, Some(&id))
            .unwrap();
        assert_eq!(state.entry(&id).unwrap().missing_since_revision, None);
        state.intent.selected = Some(id.clone());
        let (_, removed) = state
            .publish_source(&a, parse(b"[]"), 5, None, None)
            .unwrap();
        assert_eq!(removed, HashSet::from([id]));
        assert!(state.intent.selected.is_none());
        assert_eq!(state.profiles.len(), 1);
    }

    #[test]
    fn reuses_id_on_an_unambiguous_subscription_configuration_change() {
        let mut state = State::default();
        let source = state
            .add_source("https://example.test/list".into(), None)
            .unwrap();
        state
            .publish_source(
                &source,
                parse(b"socks5://u:old@localhost:1080#unique"),
                1,
                None,
                None,
            )
            .unwrap();
        let id = state.profiles[0].id.clone();
        let old_revision = state.profiles[0].profile.revision();
        state
            .publish_source(
                &source,
                parse(b"socks5://u:new@localhost:1080#unique"),
                2,
                None,
                None,
            )
            .unwrap();
        assert_eq!(state.profiles.len(), 1);
        assert_eq!(state.profiles[0].id, id);
        assert_ne!(state.profiles[0].profile.revision(), old_revision);
        assert_eq!(state.profiles[0].missing_since_revision, None);
    }

    #[test]
    fn opening_legacy_state_prunes_stale_missing_profiles_and_keeps_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state");
        let mut store = Store::open(&path).unwrap();
        let mut state = store.state.clone();
        let source = state
            .add_source("https://example.test/list".into(), None)
            .unwrap();
        state
            .publish_source(
                &source,
                parse(b"socks5://localhost:1080\nsocks5://localhost:1081\nsocks5://localhost:1082"),
                1,
                None,
                None,
            )
            .unwrap();
        let retained = state.profiles[0].id.clone();
        let stale = state.profiles[1].id.clone();
        let present = state.profiles[2].id.clone();
        state.profiles[0].missing_since_revision = Some(1);
        state.profiles[1].missing_since_revision = Some(1);
        state.intent.requested = true;
        state.intent.selected = Some(retained.clone());
        state.intent.modes.proxy = true;
        store.commit(state).unwrap();
        drop(store);

        let archive = read_archive(&path.join("state.json")).unwrap();
        assert!(archive.entry(&stale).is_none());
        assert!(archive.entry(&retained).is_some());
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.state.revision, 2);
        assert!(store.state.entry(&stale).is_none());
        assert!(store.state.entry(&present).is_some());
        assert_eq!(
            store.state.entry(&retained).unwrap().missing_since_revision,
            Some(1)
        );
        let mut state = store.state.clone();
        state.intent.requested = false;
        store.commit(state).unwrap();
        drop(store);

        let store = Store::open(&path).unwrap();
        assert!(store.state.intent.selected.is_none());
        assert_eq!(&store.state.profiles[0].id, &present);
        assert_eq!(store.state.profiles.len(), 1);
        let on_disk = read_file(File::open(path.join("state.json")).unwrap()).unwrap();
        assert_eq!(on_disk.revision, 4);
        assert_eq!(on_disk.profiles.len(), 1);
    }

    #[test]
    fn archives_round_trip_committed_revision_and_preserve_destination_until_publish() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("state");
        let mut store = Store::open(&dir).unwrap();
        assert!(Store::open(&dir).is_err());
        let mut state = store.state.clone();
        let group = state.group("Manual".into());
        let profile = parse(b"socks5://a:secret@127.0.0.1:1080")
            .profiles
            .remove(0);
        let entry = new_entry(group, None, profile);
        state.intent.selected = Some(entry.id.clone());
        state.intent.requested = true;
        state.intent.modes = Modes {
            proxy: true,
            tun: true,
        };
        state.profiles.push(entry);
        state.assets.insert("test".into(), vec![1, 2, 3]);
        store.commit(state).unwrap();
        let archive = temp.path().join("archive");
        fs::write(&archive, b"old").unwrap();
        drop(prepare_write(&archive, &store.state).unwrap());
        assert_eq!(fs::read(&archive).unwrap(), b"old");
        publish(prepare_write(&archive, &store.state).unwrap(), &archive).unwrap();
        let restored = read_archive(&archive).unwrap();
        assert_eq!(
            serde_json::to_value(restored).unwrap(),
            serde_json::to_value(&store.state).unwrap()
        );
        fs::write(&archive, b"{").unwrap();
        assert!(read_archive(&archive).is_err());
        assert_eq!(store.state.revision, 1);
    }
}
