use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use wayrill_protocol::{ApiError, Result};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayNames {
    #[serde(default)]
    pub inbound: BTreeMap<String, String>,
    #[serde(default)]
    pub outbound: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub observed: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routing: BTreeMap<String, Vec<crate::routing_log::Hop>>,
    #[serde(
        default,
        rename = "routingDefault",
        skip_serializing_if = "Option::is_none"
    )]
    pub routing_default: Option<Vec<crate::routing_log::Hop>>,
    #[serde(
        default,
        rename = "routingPredicates",
        skip_serializing_if = "Option::is_none"
    )]
    pub routing_predicates: Option<BTreeMap<String, Vec<usize>>>,
}
// Older services allow new profile fields, but reject new keys inside
// displayNames. Keep the strict IPC shape separate from the on-disk envelope.
pub(super) mod saved {
    use super::{BTreeMap, DisplayNames};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Default, Serialize, Deserialize)]
    #[serde(default, rename_all = "camelCase")]
    struct Labels {
        display_names: DisplayNames,
        #[serde(skip_serializing_if = "Option::is_none")]
        routing_predicates: Option<BTreeMap<String, Vec<usize>>>,
    }

    pub fn serialize<S: Serializer>(
        names: &DisplayNames,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut display_names = names.clone();
        Labels {
            routing_predicates: display_names.routing_predicates.take(),
            display_names,
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DisplayNames, D::Error> {
        let mut labels = Labels::deserialize(deserializer)?;
        if let Some(predicates) = labels.routing_predicates {
            labels.display_names.routing_predicates = Some(predicates);
        }
        Ok(labels.display_names)
    }
}

impl DisplayNames {
    pub fn validate(&self, config: &Value) -> Result<()> {
        let outputs: std::collections::HashSet<_> = config["outbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|outbound| outbound["tag"].as_str())
            .collect();
        if self.observed.len() > wayrill_protocol::MAX_OUTBOUNDS
            || self.observed.iter().any(|(probe, target)| {
                !probe.starts_with("wob-")
                    || !outputs.contains(probe.as_str())
                    || !outputs.contains(target.as_str())
            })
        {
            return Err(ApiError::new(
                "INVALID_PARAMS",
                "Observation mappings must reference configured outbound tags.",
            ));
        }
        for (kind, names) in [("inbounds", &self.inbound), ("outbounds", &self.outbound)] {
            if names.len() > wayrill_protocol::MAX_OUTBOUNDS {
                return Err(ApiError::new(
                    "INVALID_PARAMS",
                    "Too many endpoint display names.",
                ));
            }
            let groups = (kind == "outbounds")
                .then(|| config["routing"]["balancers"].as_array())
                .flatten();
            let tags: std::collections::HashSet<&str> = config[kind]
                .as_array()
                .into_iter()
                .flatten()
                .chain(groups.into_iter().flatten())
                .filter_map(|v| v["tag"].as_str())
                .collect();
            for (tag, name) in names {
                if !tags.contains(tag.as_str())
                    || name.is_empty()
                    || name.chars().count() > 160
                    || name.chars().any(char::is_control)
                {
                    return Err(ApiError::new("INVALID_PARAMS", "Endpoint display names must reference configured tags and contain 1-160 printable characters."));
                }
            }
        }
        crate::routing_log::validate_metadata(self, config)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_tag_membership_and_bounds() {
        let config =
            serde_json::json!({"inbounds":[{"tag":"local"}],"outbounds":[{"tag":"member-hash"}]});
        let mut names = DisplayNames::default();
        names
            .outbound
            .insert("member-hash".into(), "Friendly server".into());
        names.validate(&config).unwrap();
        let restored: DisplayNames =
            serde_json::from_value(serde_json::to_value(&names).unwrap()).unwrap();
        assert_eq!(restored.outbound["member-hash"], "Friendly server");
        for invalid in ["".to_string(), "a".repeat(161), "line\nbreak".into()] {
            names.outbound.insert("member-hash".into(), invalid);
            assert!(names.validate(&config).is_err());
        }
        names.outbound.clear();
        names.outbound.insert("missing".into(), "Server".into());
        assert!(names.validate(&config).is_err());

        let config = serde_json::json!({"outbounds":[{"tag":"dns","protocol":"dns"}],"routing":{"balancers":[{"tag":"group"}]}});
        names.outbound.clear();
        names.outbound.insert("dns".into(), "Home DNS".into());
        names
            .outbound
            .insert("group".into(), "Fastest server".into());
        names.validate(&config).unwrap();
    }
}
