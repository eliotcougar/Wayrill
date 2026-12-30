// SPDX-License-Identifier: GPL-3.0-only
use crate::{
    process::{Decision, Kind, ProcessKey, ProcessTree},
    services::ServiceSnapshot,
    Result,
};
use std::collections::HashMap;
/// Generation-aware decisions are computed while building immutable ownership
/// snapshots. Packet lookups never read process images or enumerate services.
pub struct ProcessDecisions<'a> {
    tree: &'a ProcessTree,
    services: Option<&'a ServiceSnapshot>,
    cache: HashMap<(ProcessKey, Option<&'a str>), Decision>,
    observed_since: i64,
}
impl<'a> ProcessDecisions<'a> {
    pub fn new(
        tree: &'a ProcessTree,
        observed_since: i64,
        services: Option<&'a ServiceSnapshot>,
    ) -> Self {
        Self {
            tree,
            services,
            cache: HashMap::new(),
            observed_since,
        }
    }
    pub fn current(&mut self, pid: u32, module: Option<&str>) -> Result<Decision> {
        let Some(owner) = self.tree.current_key(pid) else {
            return Ok(Decision::new(Kind::Unresolved));
        };
        let selected = self.services.is_some_and(|s| s.contains_selected(owner));
        let service = if selected {
            self.services.and_then(|s| s.resolve(owner, module))
        } else {
            None
        };
        let key = (owner, service);
        if let Some(decision) = self.cache.get(&key) {
            return Ok(decision.clone());
        }
        let decision = if selected && service.is_none()
            || self.services.is_some_and(|s| s.generation_changed(owner))
        {
            let mut decision = Decision::new(Kind::Unresolved);
            decision.process = Some(owner);
            decision.service_pending = true;
            decision
        } else {
            self.tree.decide(owner, self.observed_since, service)?
        };
        self.cache.insert(key, decision.clone());
        Ok(decision)
    }
}
