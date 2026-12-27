//! A compatible Apply replaces packet workers, not their Windows ownership.
//! Keys contain only authored network topology; rules, peers and sniffing live
//! in the replacement worker/core. A healthy live lease is still required.
use super::*;

pub(super) struct Running {
    pub key: Value,
    pub host_settings: Option<Value>,
    pub applications: Option<Value>,
    pub metadata: Option<String>,
    pub uplink: Value,
}

pub(super) fn network_key(config: &Value, capture: Option<&crate::capture::Plan>) -> Value {
    let sharing = capture.and_then(|p| p.tun_sharing.as_ref());
    let mut inputs: Vec<_> = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["protocol"] == "tun")
        .map(|i| {
            let settings = adapter_geometry(&i["settings"]);
            json!({"tag":i["tag"],"shared":sharing.is_some_and(|s| i["tag"]==s.tag),"settings":settings})
        })
        .collect();
    inputs.sort_by(|a, b| a["tag"].as_str().cmp(&b["tag"].as_str()));
    let sharing = sharing.map(|options| {
        let mut value = serde_json::to_value(options).unwrap();
        // Direct target selection changes core binding, not the native pair.
        value.as_object_mut().unwrap().remove("upstreamTags");
        value
    });
    json!({"inputs":inputs,"sharing":sharing})
}

pub(super) fn compatible(key: &Value, next: &Value) -> bool {
    key == next && replaceable(key)
}

// WFP protection belongs to the worker's session. Only replacing the
// worker requires releasing it. Live routing edits keep the whole session.
fn replaceable(key: &Value) -> bool {
    key["inputs"].as_array().is_some_and(|inputs| {
        !inputs.is_empty()
            && inputs
                .iter()
                .all(|i| allows_worker_replacement(&i["settings"]))
    })
}

fn metadata_width(input: &Value, binding: &Value) -> Result<usize> {
    let predicates = input["predicates"]
        .as_array()
        .ok_or_else(|| invalid("TUN application predicates are missing."))?;
    let width = crate::capture::identity_width(predicates.len(), input["ambiguousMask"].as_str());
    if binding["width"].as_u64() != Some(width as u64) {
        return Err(invalid("TUN metadata width mismatch."));
    }
    Ok(width)
}

pub(super) fn application_provider(
    host: &crate::attribution::Host,
    input: Option<Value>,
    options: Option<&sharing::Options>,
) -> Result<(Option<attribution::Provider>, Option<String>)> {
    let mut applications = None;
    let mut endpoint = None;
    if let Some(input) = input {
        let nat_tag = input["natTag"].as_str().map(str::to_owned);
        let provider = host.acquire()?;
        let result = (|| {
            let result = provider.route(
                "applications.start",
                input.clone(),
                &std::sync::atomic::AtomicBool::new(false),
            )?;
            let port = result["port"]
                .as_u64()
                .filter(|p| (1..=65535).contains(p))
                .ok_or_else(|| invalid("Invalid TUN metadata port."))?;
            let secret = result["secret"]
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
                .ok_or_else(|| invalid("Invalid TUN metadata identity."))?;
            let width = metadata_width(&input, &result)?;
            let mut address = format!("127.0.0.1:{port}:{secret}:{width}");
            if let Some(tag) = nat_tag {
                if !matches!(tag.as_str(), "wr-n" | "wayrill-runtime-nat")
                    || result["natTag"].as_str() != Some(&tag)
                {
                    return Err(invalid("Invalid NAT metadata scope."));
                }
                address.push(':');
                address.push_str(&tag);
            }
            Ok((result, address))
        })()
        .inspect_err(|_| provider.stop_observer())?;
        endpoint = Some(result.1);
        applications = Some(attribution::Provider::supervise(
            host.clone(),
            provider,
            input,
            result.0,
        )?);
    }
    if let Some(options) = options.filter(|options| options.ipv6) {
        endpoint = Some(format!(
            "{}|{}/64",
            endpoint.unwrap_or_default(),
            clients::prefix(&options.private_id)
        ));
    }
    Ok((applications, endpoint))
}

impl Manager {
    pub fn can_replace(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<bool> {
        Ok(self.running.as_ref().is_some_and(|r| replaceable(&r.key))
            && self.can_keep_running(config, capture)?)
    }

    pub fn can_keep_running(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<bool> {
        if self.retirement_pending.is_some() {
            return Ok(false);
        }
        let Some(running) = &self.running else {
            return Ok(false);
        };
        if running.key != network_key(config, capture) {
            return Ok(false);
        }
        let (host_name, shared_name) = Self::requested_names(config, capture)?;
        if host_name.is_some() != self.core.is_some()
            || shared_name.is_some() != self.keeper.is_some()
        {
            return Ok(false);
        }
        if !self.adapters.preferences()?.reuse_adapters
            && (host_name.is_some_and(|name| self.adapter.as_ref().is_some_and(|a| a.name != name))
                || shared_name.is_some_and(|name| {
                    self.keeper
                        .as_ref()
                        .is_some_and(|k| k.adapter_name() != Some(name))
                }))
        {
            return Ok(false);
        }
        if self.adapter_recovery_error.is_some() || self.core.is_none() && self.keeper.is_none() {
            return Ok(false);
        }
        self.poll()?;
        let running = self.running.as_ref().unwrap();
        let Some(uplink) = &self.uplink else {
            return Ok(false);
        };
        let options = capture.and_then(|p| p.tun_sharing.as_ref());
        let host = config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["protocol"] == "tun" && options.is_none_or(|o| i["tag"] != o.tag));
        let requested = if let Some(host) = host {
            uplink_except(&host["settings"], self.owned_host_index())?
        } else if let Some(options) = options {
            guid_uplink(&options.public_id)?
        } else {
            return Ok(false);
        };
        if &requested != uplink {
            return Ok(false);
        }
        if running.uplink != network::snapshot(uplink)? {
            return Ok(false);
        }
        if let (Some(adapter), Some(settings)) = (&self.adapter, &running.host_settings) {
            if !adapter.identity_ready()? || !configuration::ready(adapter.index, settings)? {
                return Ok(false);
            }
        } else if self.adapter.is_some() || running.host_settings.is_some() {
            return Ok(false);
        }
        if let Some(keeper) = &mut self.keeper {
            if keeper.call("canReplace", json!({}))?["compatible"] != true {
                return Ok(false);
            }
        }
        self.check_names(config, capture)?;
        Ok(true)
    }

    fn requested_names<'a>(
        config: &'a Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<(Option<&'a str>, Option<&'a str>)> {
        let sharing = capture.and_then(|p| p.tun_sharing.as_ref());
        let mut names = (None, None);
        for input in config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["protocol"] == "tun")
        {
            let shared = sharing.is_some_and(|s| input["tag"] == s.tag);
            let name = adapter_name(&input["settings"], shared)?;
            if shared {
                names.1 = Some(name);
            } else {
                names.0 = Some(name);
            }
        }
        Ok(names)
    }
    pub(crate) fn check_names(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<()> {
        let (host, shared) = Self::requested_names(config, capture)?;
        if let Some(name) = host {
            self.adapter
                .as_ref()
                .ok_or_else(|| invalid("Owned host adapter is missing."))?
                .check_name(name)?;
        }
        if let Some(name) =
            shared.filter(|name| self.keeper.as_ref().and_then(|k| k.adapter_name()) != Some(*name))
        {
            self.keeper
                .as_mut()
                .ok_or_else(|| invalid("Owned sharing keeper is missing."))?
                .call("rename", json!({"name":name,"checkOnly":true}))?;
        }
        Ok(())
    }
    pub(crate) fn rename(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<()> {
        // Preflight both before changing either, then rely on activation rollback
        // for a later native/property/storage failure. No device is enumerated.
        self.check_names(config, capture)?;
        let (host, shared) = Self::requested_names(config, capture)?;
        if let Some(name) = host {
            self.adapter.as_mut().unwrap().rename(name)?;
            if let Some(settings) = &mut self.adapter_settings {
                settings["name"] = json!(name);
            }
            if let Some(settings) = self.running.as_mut().and_then(|r| r.host_settings.as_mut()) {
                settings["name"] = json!(name);
            }
        }
        if let Some(name) =
            shared.filter(|name| self.keeper.as_ref().and_then(|k| k.adapter_name()) != Some(*name))
        {
            self.keeper
                .as_mut()
                .unwrap()
                .call("rename", json!({"name":name}))?;
        }
        Ok(())
    }

    pub fn owned_host_index(&self) -> Option<u32> {
        self.adapter.as_ref().map(|a| a.index)
    }

    // The routing core starts before its privileged adapter. Only a compatible
    // warm replacement may reuse the previous observer and its authenticated endpoint.
    pub fn prepare_router(
        &mut self,
        plan: Option<&mut Plan>,
        warm: bool,
    ) -> Result<Option<native::PacketRouter>> {
        let Some(plan) = plan else {
            return Ok(None);
        };
        let mut router = native::PacketRouter {
            priority: plan.priority.take(),
            host: None,
            sharing: None,
            metadata: None,
        };
        if plan.primary.shared_source {
            router.sharing = Some((plan.primary.tag.clone(), plan.primary.connect()?));
            return Ok(Some(router));
        }
        router.host = Some(plan.primary.connect()?);
        if let Some(shared) = &mut plan.secondary {
            router.sharing = Some((shared.tag.clone(), shared.connect()?));
        }
        let previous = self.running.as_ref().filter(|r| {
            warm && self.applications.is_some()
                && r.applications == plan.applications
                && compatible(&r.key, &plan.network_key)
        });
        let (provider, metadata) = if let Some(metadata) = previous.and_then(|r| r.metadata.clone())
        {
            (None, Some(metadata))
        } else {
            // Only one ETW observer may own the session. A failed attempt leaves
            // self.applications empty so rollback cannot reuse its stale secret.
            drop(self.applications.take());
            application_provider(
                &self.host_attribution,
                plan.applications.clone(),
                plan.sharing_options.as_ref(),
            )?
        };
        let metadata = metadata.ok_or_else(|| invalid("Missing TUN application observer."))?;
        plan.pending = Some(PendingObserver {
            provider,
            metadata: metadata.clone(),
        });
        router.metadata = Some(metadata);
        Ok(Some(router))
    }

    pub fn replace(
        &mut self,
        exe: &Path,
        mut plan: Plan,
        events: Arc<Events>,
        generation: u64,
    ) -> Result<()> {
        let running = self
            .running
            .as_ref()
            .ok_or_else(|| invalid("TUN update has no live network lease."))?;
        if !compatible(&running.key, &plan.network_key)
            || self.uplink.as_ref() != Some(&plan.primary.uplink)
            || running.uplink != network::snapshot(&plan.primary.uplink)?
        {
            return Err(invalid(
                "TUN network topology changed during Apply; recovery is required.",
            ));
        }
        if let Some(guard) = &self.uplink_guard {
            guard.check()?;
        }
        let options = plan.sharing_options.take();
        if plan.primary.shared_source {
            return self.replace_shared(plan.primary, options.as_ref());
        }
        let adapter = self
            .adapter
            .as_ref()
            .ok_or_else(|| invalid("The owned host TUN is missing."))?;
        let previous_settings = running
            .host_settings
            .as_ref()
            .ok_or_else(|| invalid("Host TUN configuration checkpoint is missing."))?;
        if !adapter.identity_ready()? || !configuration::ready(adapter.index, previous_settings)? {
            return Err(invalid("The owned host TUN settings changed during Apply."));
        }
        let settings = plan.primary.adapter_settings.clone();
        let pending = plan.take_observer()?;
        if let Some(core) = self.core.take() {
            core.stop()?;
        }
        let core = launch_adapter(
            exe,
            adapter,
            &settings,
            true,
            plan.primary.take_packets()?,
            native::AdapterRole::Host { events, generation },
        )?;
        wait_started(&core)?;
        if !routes_ready(
            adapter.index,
            &prefixes(&settings, "autoSystemRoutingTable")?,
        )? {
            return Err(invalid("Retained TUN capture routes are no longer ready."));
        }
        self.core = Some(core);
        if let Some(provider) = pending.provider {
            self.applications = Some(provider);
        }
        let running = self.running.as_mut().unwrap();
        running.host_settings = Some(settings);
        running.applications = plan.applications;
        running.metadata = Some(pending.metadata);
        self.adapter_settings = Some(plan.primary.adapter_settings);
        // Publish the live attribution identity before another worker can
        // fail: rollback must never reuse a replaced provider's old secret.
        // Shared IPv6 uses the same host LUID and return routes throughout.
        if let Some(shared) = plan.secondary {
            self.replace_shared(shared, options.as_ref())?;
        }
        Ok(())
    }

    fn replace_shared(
        &mut self,
        mut plan: AdapterPlan,
        options: Option<&sharing::Options>,
    ) -> Result<()> {
        let packets = plan.take_packets()?;
        let options = options.ok_or_else(|| invalid("Sharing selection is missing."))?;
        self.keeper
            .as_mut()
            .ok_or_else(|| invalid("The sharing keeper is missing."))?
            .attach(
                "replaceWorker",
                json!({"settings":plan.adapter_settings,"options":options}),
                packets,
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn observer_must_use_the_width_of_the_reserved_identity() {
        // A priority condition can occupy the last bit of a full routing profile.
        for count in [4, 8, 12] {
            let mut input = json!({"predicates":vec![json!([]);count]});
            let normal = json!({"width":count / 4});
            let padded = json!({"width":count / 4 + 1});
            assert_eq!(metadata_width(&input, &normal).unwrap(), count / 4);
            assert!(metadata_width(&input, &padded).is_err());
            input["ambiguousMask"] = json!(format!("{:x}", 1usize << count));
            assert_eq!(metadata_width(&input, &padded).unwrap(), count / 4 + 1);
            assert!(metadata_width(&input, &normal).is_err());
        }
    }

    fn config() -> Value {
        json!({"inbounds":[{"protocol":"tun","tag":"host","settings":{"name":"Wayrill-TUN","gateway":["10.90.0.1/24"],"dns":["1.1.1.1"],"mtu":1500,"autoSystemRoutingTable":["0.0.0.0/1","128.0.0.0/1"],"autoOutboundsInterface":"auto"}}],"outbounds":[{"tag":"direct","protocol":"freedom"}],"routing":{"rules":[{"domain":["domain:example.org"],"outboundTag":"direct"}]}})
    }
    #[test]
    fn rules_peers_sniffing_and_level_do_not_rebuild_network_ownership() {
        let config = config();
        let key = network_key(&config, None);
        let mut next = config.clone();
        next["routing"]["rules"][0]["domain"] = json!(["domain:other.example"]);
        next["outbounds"] = json!([{"tag":"new","protocol":"socks","settings":{"address":"peer.example","port":1080}}]);
        next["inbounds"][0]["sniffing"] = json!({"enabled":true,"destOverride":["tls"]});
        next["inbounds"][0]["settings"]["userLevel"] = json!(2);
        assert!(compatible(&key, &network_key(&next, None)));
    }
    #[test]
    fn every_adapter_geometry_change_uses_full_reconfiguration() {
        let config = config();
        let key = network_key(&config, None);
        for (field, value) in [
            ("gateway", json!(["10.91.0.1/24"])),
            ("dns", json!(["9.9.9.9"])),
            ("mtu", json!(1420)),
            ("autoSystemRoutingTable", json!(["203.0.113.0/24"])),
            ("autoSystemWfpBlockLeak", json!(["dns"])),
        ] {
            let mut next = config.clone();
            next["inbounds"][0]["settings"][field] = value;
            assert!(!compatible(&key, &network_key(&next, None)), "{field}");
        }
        let mut wfp = config;
        wfp["inbounds"][0]["settings"]["autoSystemWfpBlockLeak"] = json!(["dns"]);
        let wfp = network_key(&wfp, None);
        assert!(!compatible(&wfp, &wfp));
        assert!(!compatible(&json!({"inputs":[]}), &json!({"inputs":[]})));
    }
    #[test]
    fn alias_edits_preserve_the_authored_network_topology() {
        let old = config();
        let mut next = old.clone();
        next["inbounds"][0]["settings"]["name"] = json!("Owned renamed TUN");
        assert!(compatible(
            &network_key(&old, None),
            &network_key(&next, None)
        ));
    }
    #[test]
    fn input_order_does_not_change_the_owned_network_key() {
        let mut config = config();
        let mut second = config["inbounds"][0].clone();
        second["tag"] = json!("another");
        config["inbounds"].as_array_mut().unwrap().push(second);
        let key = network_key(&config, None);
        config["inbounds"].as_array_mut().unwrap().reverse();
        assert_eq!(key, network_key(&config, None));
    }
    #[test]
    fn automatic_monitor_pinning_uses_a_separate_live_uplink_check() {
        let mut config = config();
        let key = network_key(&config, None);
        config["inbounds"][0]["settings"]["autoOutboundsInterface"] = json!("Ethernet");
        assert!(compatible(&key, &network_key(&config, None)));
    }
    #[test]
    fn sharing_pair_and_ipv6_changes_are_cold_but_direct_targets_are_not() {
        let mut config = config();
        let mut shared = config["inbounds"][0].clone();
        shared["tag"] = json!("shared");
        shared["settings"]["name"] = json!("Wayrill-ICS");
        config["inbounds"].as_array_mut().unwrap().push(shared);
        let mut capture: crate::capture::Plan=serde_json::from_value(json!({"version":1,"inputs":[],"tunSharing":{"tag":"shared","expectedVersion":"a".repeat(64),"publicId":"22944640-3598-4b5d-aa13-06ea38f26fb0","privateId":"830b3b6e-fa82-4103-8ff5-66f93d1dafa4","upstreamTags":["direct"],"ipv6":false}})).unwrap();
        let key = network_key(&config, Some(&capture));
        capture.tun_sharing.as_mut().unwrap().upstream_tags = vec!["another-direct".into()];
        assert!(compatible(&key, &network_key(&config, Some(&capture))));
        for property in ["publicId", "privateId", "expectedVersion", "ipv6", "tag"] {
            let mut value = serde_json::to_value(&capture).unwrap();
            value["tunSharing"][property] = if property == "ipv6" {
                json!(true)
            } else {
                json!("changed")
            };
            let changed = serde_json::from_value::<crate::capture::Plan>(value).unwrap();
            assert!(
                !compatible(&key, &network_key(&config, Some(&changed))),
                "{property}"
            );
        }
        assert!(!compatible(&key, &network_key(&config, None)));
        config["inbounds"].as_array_mut().unwrap().pop();
        assert!(!compatible(&key, &network_key(&config, Some(&capture))));
    }
}
