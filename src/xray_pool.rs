use crate::adapter::{Core, validate_native};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;

static COST_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[0-9]+(\.[0-9]+)?").expect("Xray cost number pattern"));

fn cost_value(cost: &Value) -> Option<f64> {
    if !matches!(cost["regexp"], Value::Null | Value::Bool(false)) {
        return None;
    }
    let pattern = cost["match"]
        .as_str()
        .filter(|pattern| !pattern.is_empty())?;
    let value = match cost.get("value") {
        None | Some(Value::Null) => 0.0,
        Some(value) => value.as_f64()?,
    };
    let value = if value > 0.0 {
        value
    } else {
        COST_NUMBER
            .find(pattern)
            .map_or(Some(1.0), |number| number.as_str().parse().ok())?
    };
    (value.is_finite() && value > 0.0).then_some(value)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pool {
    outbounds: Vec<Value>,
    selector: Vec<String>,
    subjects: Vec<String>,
    fallback: String,
    strategy: Value,
}

pub(crate) struct Compiled {
    pub outbounds: Vec<Value>,
    pub balancer: Value,
    pub subjects: Vec<String>,
}

impl Pool {
    pub(crate) fn fallback_outbound(&self) -> Option<&Value> {
        self.outbounds
            .iter()
            .find(|outbound| outbound["tag"].as_str() == Some(&self.fallback))
    }

    pub(crate) fn from_provider(row: &Value, outbounds: &[Value]) -> Result<Self, &'static str> {
        let routing = &row["routing"];
        let [balancer] = routing["balancers"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        else {
            return Err("Xray server pool requires a single balancer");
        };
        let terminal = routing["rules"]
            .as_array()
            .and_then(|rules| rules.last())
            .and_then(Value::as_object)
            .ok_or("Xray server pool has no default route")?;
        if balancer["tag"]
            .as_str()
            .filter(|tag| !tag.is_empty())
            .is_none()
            || terminal.get("balancerTag") != Some(&balancer["tag"])
            || terminal
                .get("network")
                .is_some_and(|network| !matches!(network.as_str(), Some("tcp,udp" | "udp,tcp")))
            || terminal.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "balancerTag" | "inboundTag" | "network" | "type"
                )
            })
            || !routing["script"].is_null()
            || !row["burstObservatory"].is_null()
        {
            return Err("unsupported Xray server pool routing or observation setup");
        }
        let strings = |value: &Value| -> Result<Vec<String>, &'static str> {
            value
                .as_array()
                .ok_or("missing Xray server pool selectors")?
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_owned)
                        .ok_or("invalid Xray server pool selector")
                })
                .collect()
        };
        let selector = strings(&balancer["selector"])?;
        let subjects = strings(&row["observatory"]["subjectSelector"])?;
        let mut proxies = Vec::new();
        for outbound in outbounds {
            if matches!(
                outbound["protocol"].as_str(),
                Some("freedom" | "blackhole" | "dns")
            ) {
                let tag = outbound["tag"].as_str().unwrap_or_default();
                if selector
                    .iter()
                    .chain(&subjects)
                    .any(|prefix| tag.starts_with(prefix))
                {
                    return Err("Xray server pool includes a local outbound");
                }
            } else {
                proxies.push(outbound.clone());
            }
        }
        Ok(Self {
            outbounds: proxies,
            selector,
            subjects,
            fallback: balancer["fallbackTag"].as_str().unwrap_or_default().into(),
            strategy: balancer["strategy"].clone(),
        })
    }

    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let mut tags = BTreeSet::new();
        for outbound in &self.outbounds {
            validate_native(Core::Xray, outbound)?;
            if outbound["protocol"] == "wireguard"
                || !outbound["streamSettings"]["sockopt"].is_null()
                || !outbound["settings"]["reverse"].is_null()
            {
                return Err("Xray server pool requires an unsupported outbound dependency");
            }
            let tag = outbound["tag"]
                .as_str()
                .filter(|tag| !tag.is_empty())
                .ok_or("missing Xray server pool outbound tag")?;
            if !tags.insert(tag) {
                return Err("duplicate Xray server pool outbound tag");
            }
        }
        if !tags.contains(self.fallback.as_str()) {
            return Err("Xray server pool fallback must be a proxied outbound");
        }
        let mut count = 0;
        for tag in tags {
            if self.selector.iter().any(|prefix| tag.starts_with(prefix)) {
                if !self.subjects.iter().any(|prefix| tag.starts_with(prefix)) {
                    return Err("Xray server pool member is missing from the observatory");
                }
                count += 1;
            }
        }
        if count == 0
            || !matches!(
                self.strategy["type"].as_str(),
                Some("leastPing" | "leastLoad")
            )
        {
            return Err("unsupported Xray server pool strategy or empty member list");
        }
        if let Some(costs) = self.strategy["settings"].get("costs") {
            let costs = costs.as_array().ok_or("invalid Xray server pool costs")?;
            if costs.iter().any(|cost| cost_value(cost).is_none()) {
                return Err("unsupported Xray server pool cost rule");
            }
        }
        Ok(())
    }

    pub(crate) fn compile(&self, name: &str) -> Result<Compiled, &'static str> {
        self.validate()?;
        let mut outbounds = self.outbounds.clone();
        let mut selected = Vec::new();
        let mut subjects = Vec::new();
        let mut fallback = String::new();
        let mut strategy = self.strategy.clone();
        let mut costs = Vec::new();
        for (index, outbound) in outbounds.iter_mut().enumerate() {
            let original = outbound["tag"].as_str().expect("validated tag");
            // The trailing slash makes each generated tag unique under prefix matching.
            let tag = format!("{name}/{index}/");
            if self
                .selector
                .iter()
                .any(|prefix| original.starts_with(prefix))
            {
                selected.push(tag.clone());
            }
            if self
                .subjects
                .iter()
                .any(|prefix| original.starts_with(prefix))
            {
                subjects.push(tag.clone());
            }
            if self.fallback == original {
                fallback.clone_from(&tag);
            }
            if let Some(cost) = strategy["settings"]["costs"].as_array().and_then(|costs| {
                costs
                    .iter()
                    .find(|cost| original.contains(cost["match"].as_str().expect("validated cost")))
            }) {
                costs.push(json!({"match":tag, "regexp":false, "value":cost_value(cost)}));
            }
            outbound["tag"] = json!(tag);
        }
        if strategy["settings"].get("costs").is_some() {
            strategy["settings"]["costs"] = json!(costs);
        }
        Ok(Compiled {
            outbounds,
            balancer: json!({"tag":name,"selector":selected,"fallbackTag":fallback,"strategy":strategy}),
            subjects,
        })
    }
}

pub(crate) fn observatory(subjects: Vec<String>) -> Value {
    json!({
        "subjectSelector":subjects, "enableConcurrency":true, "probeInterval":"2m",
        "probeUrl":"https://www.google.com/generate_204"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapter::{Listeners, render, render_probes, select},
        profile::{Profile, parse, parse_link},
        routing::{DIRECT, Policy},
    };

    fn provider() -> Value {
        json!({
            "remarks":"Example pool",
            "inbounds":[{"protocol":"socks","tag":"provider","listen":"0.0.0.0","port":9999}],
            "outbounds":[
                {"protocol":"socks","tag":"node-7","settings":{"servers":[{"address":"127.0.0.1","port":1234}]}},
                {"protocol":"socks","tag":"node-8","settings":{"servers":[{"address":"127.0.0.1","port":1235}]}},
                {"protocol":"freedom","tag":"direct"}
            ],
            "routing":{"rules":[
                {"type":"field","domain":["example.test"],"outboundTag":"direct"},
                {"type":"field","inboundTag":["provider"],"balancerTag":"best","network":"tcp,udp"}
            ],"balancers":[{"tag":"best","selector":["node-"],"fallbackTag":"node-8","strategy":{
                "type":"leastLoad","settings":{"costs":[{"match":"node-7","value":0}]}
            }}]},
            "observatory":{"subjectSelector":["node-"],"probeUrl":"http://example.test/"}
        })
    }

    #[test]
    fn native_pool_uses_app_routing_and_namespaced_probe_routes() {
        let report = parse(provider().to_string().as_bytes());
        assert!(report.rejected.is_empty());
        let saved = serde_json::to_string(&report.profiles[0]).unwrap();
        let pool: Profile = serde_json::from_str(&saved).unwrap();
        let defaults: crate::state::Settings = serde_json::from_str("{}").unwrap();
        assert!(!defaults.background_balancing);
        assert_ne!(
            pool.measurement_revision(true),
            pool.measurement_revision(false)
        );
        assert!(pool.source_identity().is_some());
        assert_eq!(select(&pool, Core::SingBox).unwrap().core, Core::Xray);
        let config = render(
            &pool,
            Core::Xray,
            &Policy::parse("default direct\n[proxy]\nip:192.0.2.0/24").unwrap(),
            Listeners {
                traffic: 1080,
                gateway: 1081,
            },
            true,
        )
        .unwrap();
        assert_eq!(config["inbounds"][0]["listen"], "127.0.0.1");
        assert_eq!(config["outbounds"][0]["protocol"], "blackhole");
        assert_eq!(config["routing"]["rules"][0]["balancerTag"], "pool");
        assert_eq!(
            config["routing"]["rules"][1],
            json!({
                "type":"field","inboundTag":["traffic"],"ip":["192.0.2.0/24"],"balancerTag":"pool"
            })
        );
        assert_eq!(config["routing"]["rules"][2]["outboundTag"], "direct");
        assert_eq!(config["routing"]["balancers"][0]["fallbackTag"], "pool/1/");
        assert_eq!(
            config["routing"]["balancers"][0]["strategy"]["settings"]["costs"][0]["value"].as_f64(),
            Some(7.0)
        );
        assert!(
            config["observatory"]["probeUrl"]
                .as_str()
                .unwrap()
                .starts_with("https://")
        );

        let share = parse_link("socks5://127.0.0.1:1236").unwrap();
        let profiles = [(&pool, 1080), (&share, 1081), (&pool, 1082)];
        let probes = render_probes(Core::Xray, &profiles, true, None).unwrap();
        assert_eq!(probes["routing"]["rules"][0]["balancerTag"], "probe-out-0");
        assert_eq!(probes["routing"]["rules"][1]["outboundTag"], "probe-out-1");
        assert_eq!(probes["routing"]["rules"][2]["balancerTag"], "probe-out-2");
        assert_eq!(
            probes["routing"]["balancers"][1]["fallbackTag"],
            "probe-out-2/1/"
        );
        assert_eq!(
            probes["observatory"]["subjectSelector"],
            json!([
                "probe-out-0/0/",
                "probe-out-0/1/",
                "probe-out-2/0/",
                "probe-out-2/1/"
            ])
        );
        let active = render(
            &pool,
            Core::Xray,
            &Policy::parse(DIRECT).unwrap(),
            Listeners {
                traffic: 1080,
                gateway: 1081,
            },
            false,
        )
        .unwrap();
        assert!(active.get("observatory").is_none());
        assert!(active["routing"].get("balancers").is_none());
        assert_eq!(active["routing"]["rules"][0]["outboundTag"], "proxy");
        assert_eq!(
            active["outbounds"][1]["settings"]["servers"][0]["port"],
            1235
        );
        let probes = render_probes(Core::Xray, &profiles, false, None).unwrap();
        assert!(probes.get("observatory").is_none());
        assert!(probes["routing"].get("balancers").is_none());
        assert_eq!(probes["routing"]["rules"][0]["outboundTag"], "probe-out-0");
        assert_eq!(
            probes["outbounds"][1]["settings"]["servers"][0]["port"],
            1235
        );
        assert_eq!(
            probes["outbounds"][3]["settings"]["servers"][0]["port"],
            1235
        );
    }

    #[test]
    fn pool_with_direct_fallback_does_not_import() {
        let mut row = provider();
        row["routing"]["balancers"][0]["fallbackTag"] = json!("direct");
        let report = parse(row.to_string().as_bytes());
        assert!(report.profiles.is_empty());
        assert!(
            report.rejected[0]
                .reason
                .contains("fallback must be a proxied outbound")
        );
    }
}
