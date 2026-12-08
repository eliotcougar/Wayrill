// SPDX-License-Identifier: GPL-3.0-only
use crate::{text, Error, Result};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::Arc};

fn yes() -> bool {
    true
}
fn name_mode() -> String {
    "name".into()
}
#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selector {
    pub kind: String,
    pub value: String,
    #[serde(default = "name_mode")]
    pub mode: String,
    #[serde(default)]
    pub children: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}
#[derive(Debug, Clone)]
pub struct Identity {
    pub name: String,
    pub path: Option<String>,
    pub package: Option<String>,
}
impl Identity {
    pub fn new(name: &str, path: Option<&str>, package: Option<&str>) -> Self {
        Self {
            name: text::stem(name).into(),
            path: path.map(|p| p.replace('\\', "/")),
            package: package.map(str::to_owned),
        }
    }
}
#[derive(Debug)]
struct Row {
    kind: String,
    mode: String,
    children: bool,
    value: String,
    name: String,
}
impl Row {
    fn from(selector: &Selector) -> Result<Self> {
        if !matches!(selector.kind.as_str(), "process" | "service" | "package") {
            return Err(Error::invalid("Unknown selector."));
        }
        if !matches!(selector.mode.as_str(), "name" | "path" | "folder") {
            return Err(Error::invalid("Unknown process mode."));
        }
        let mut value = selector.value.trim().trim_matches('"').replace('\\', "/");
        if selector.kind == "process" {
            if selector.mode == "name" {
                value = text::filename(&value).into();
            } else if selector.mode == "folder" && !value.ends_with('/') {
                if value
                    .get(value.len().saturating_sub(4)..)
                    .is_some_and(|s| s.eq_ignore_ascii_case(".exe"))
                {
                    value.truncate(value.rfind('/').map(|i| i + 1).unwrap_or(0));
                } else {
                    value.push('/');
                }
            }
        }
        Ok(Self {
            name: text::stem(&value).into(),
            value,
            kind: selector.kind.clone(),
            mode: selector.mode.clone(),
            children: selector.children,
        })
    }
    fn matches(&self, lineage: &[Identity], service: Option<&str>) -> bool {
        self.match_index(lineage, service).is_some()
    }
    fn match_index(&self, lineage: &[Identity], service: Option<&str>) -> Option<usize> {
        if self.kind == "service" {
            return service.filter(|s| text::equal(s, &self.value)).map(|_| 0);
        }
        lineage
            .iter()
            .take(if self.children { lineage.len() } else { 1 })
            .position(|p| {
                if self.kind == "package" {
                    return p
                        .package
                        .as_deref()
                        .is_some_and(|s| text::equal(s, &self.value));
                }
                match self.mode.as_str() {
                    "folder" => p
                        .path
                        .as_deref()
                        .is_some_and(|s| text::starts_with(s, &self.value)),
                    "path" => p
                        .path
                        .as_deref()
                        .is_some_and(|s| text::equal(s, &self.value)),
                    _ => text::equal(&p.name, &self.name),
                }
            })
    }
    fn needs_path(&self, name: &str, ancestor: bool) -> bool {
        self.kind == "process"
            && (!ancestor || self.children)
            && (self.mode == "folder"
                || self.mode == "path" && text::equal(text::filename(&self.value), name))
    }
}
pub struct SharedPolicy {
    predicates: Vec<Vec<Row>>,
    masks: HashSet<Arc<str>>,
    pub has_packages: bool,
    pub packages_include_children: bool,
    pub service_names: Vec<String>,
}
fn rows(selectors: &[Selector]) -> Result<Vec<Row>> {
    selectors
        .iter()
        .filter(|s| s.enabled)
        .map(Row::from)
        .collect()
}
fn profile_mask(matches: impl Iterator<Item = bool>, width: usize) -> String {
    let mut mask = vec![0u8; width];
    for (i, matched) in matches.enumerate() {
        if matched {
            let pos = mask.len() - 1 - i / 4;
            mask[pos] |= 1 << (i % 4);
        }
    }
    mask.into_iter()
        .map(|n| char::from(b"0123456789abcdef"[usize::from(n)]))
        .collect()
}
/// Evaluate supplied identities with the same matcher used by live capture.
/// This operation does not start observation or claim ownership of real flows.
pub fn evaluate(value: &serde_json::Value) -> Result<serde_json::Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Person {
        name: String,
        path: Option<String>,
        package: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Evaluation {
        predicates: Vec<Vec<Selector>>,
        lineage: Vec<Person>,
        service: Option<String>,
        #[serde(rename = "maskCount")]
        mask_count: usize,
        #[serde(rename = "maskWidth")]
        mask_width: usize,
    }
    let input: Evaluation = serde_json::from_value(value.clone())?;
    if input.predicates.len() > 32768
        || input.lineage.len() > 64
        || input.predicates.iter().map(Vec::len).sum::<usize>() > 32768
    {
        return Err(Error::invalid("Application diagnostic exceeds its limit."));
    }
    let lineage = input
        .lineage
        .iter()
        .map(|p| Identity::new(&p.name, p.path.as_deref(), p.package.as_deref()))
        .collect::<Vec<_>>();
    let matches = input
        .predicates
        .iter()
        .map(|p| {
            Ok(rows(p)?
                .iter()
                .any(|r| r.matches(&lineage, input.service.as_deref())))
        })
        .collect::<Result<Vec<bool>>>()?;
    if input.mask_count > matches.len()
        || input.mask_width < input.mask_count.div_ceil(4).max(1)
        || input.mask_width > 8192
    {
        return Err(Error::invalid("Invalid application diagnostic mask."));
    }
    Ok(
        serde_json::json!({"mask":profile_mask(matches.iter().take(input.mask_count).copied(), input.mask_width),"matches":matches}),
    )
}

impl SharedPolicy {
    pub fn new(predicates: &[Vec<Selector>], masks: &[String]) -> Result<Self> {
        if masks.is_empty() {
            return Err(Error::invalid("TUN requires compiled identity metadata."));
        }
        let predicates = predicates
            .iter()
            .map(|group| rows(group))
            .collect::<Result<Vec<_>>>()?;
        let (mut has_packages, mut packages_include_children, mut service_names) =
            (false, false, Vec::new());
        for row in predicates.iter().flatten() {
            if row.kind == "package" {
                has_packages = true;
                packages_include_children |= row.children;
            }
            if row.kind == "service"
                && !service_names
                    .iter()
                    .any(|s: &String| text::equal(s, &row.value))
            {
                service_names.push(row.value.clone());
            }
        }
        Ok(Self {
            predicates,
            masks: masks.iter().map(|mask| Arc::from(mask.as_str())).collect(),
            has_packages,
            packages_include_children,
            service_names,
        })
    }

    pub fn needs_path(&self, name: &str, ancestor: bool) -> bool {
        self.predicates
            .iter()
            .flatten()
            .any(|row| row.needs_path(name, ancestor))
    }

    pub fn classify(
        &self,
        lineage: &[Identity],
        service: Option<&str>,
        witnesses: &mut Vec<(usize, usize)>,
    ) -> Result<Arc<str>> {
        let mask = profile_mask(
            self.predicates.iter().enumerate().map(|(predicate, rows)| {
                // Prefer the owner over an ancestor when both satisfy an OR group.
                let mut witness = None;
                for row in rows {
                    if let Some(index) = row.match_index(lineage, service) {
                        witness = Some(witness.map_or(index, |old: usize| old.min(index)));
                        if index == 0 {
                            break;
                        }
                    }
                }
                if let Some(index) = witness {
                    witnesses.push((predicate, index));
                }
                witness.is_some()
            }),
            self.predicates.len().div_ceil(4).max(1),
        );
        self.masks.get(mask.as_str()).cloned().ok_or_else(|| {
            Error::invalid("A Windows process identity is absent from its compiled profiles.")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn supplied_application_diagnostics_share_child_service_and_package_matching() {
        let selector = |kind: &str, value: &str, mode: &str, children: bool| serde_json::json!({"kind":kind,"value":value,"mode":mode,"children":children});
        let result=evaluate(&serde_json::json!({"predicates":[[selector("process","parent.exe","name",true)],[selector("process","parent.exe","name",false)],[selector("package","package.name","name",false)],[selector("service","DnsService","name",false)],[selector("process","C:\\Apps\\","folder",false)]],"lineage":[{"name":"child.exe","path":"C:\\Apps\\child.exe","package":"package.name"},{"name":"parent.exe","path":null,"package":null}],"service":"dnsservice","maskCount":5,"maskWidth":2})).unwrap();
        assert_eq!(
            result["matches"],
            serde_json::json!([true, false, true, true, true])
        );
        assert_eq!(result["mask"], "1d");
        assert!(evaluate(&serde_json::json!({"predicates":[],"lineage":[],"service":null,"maskCount":1,"maskWidth":1})).is_err());
    }
}
