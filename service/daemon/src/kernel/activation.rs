use super::*;

struct LiveUpdate {
    old_main: Value,
    new_main: Value,
    session: Option<crate::routing_log::Session>,
    attempted: bool,
}

/// Exactly one forward plan and its inverse. Payloads retain the resources
/// needed for rollback until the durable checkpoint has been released.
enum ActivationPlan {
    Replace(RestartMode),
    Rename { attempted: bool },
    Rules(Box<LiveUpdate>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ActivationKind {
    Apply,
    RefreshOutbounds,
    Restart,
    Recover,
    RefreshResources,
    Rebuild,
}
impl ActivationKind {
    fn runtime_only(self) -> bool {
        matches!(self, Self::Restart | Self::Recover | Self::RefreshResources)
    }
    pub(super) fn can_reuse_runtime(self) -> bool {
        matches!(self, Self::Apply | Self::RefreshOutbounds)
    }
}

/// One immutable rollback authority owns all identities that must outlive a
/// candidate, including its FakeDNS mappings and resolved bootstrap hosts.
struct PreviousRuntime {
    generation: u64,
    revision: u64,
    profile: Option<Profile>,
    was_running: bool,
    wanted_running: bool,
    sharing_native: crate::tun::sharing::NativeIntent,
    bootstrap: Option<Value>,
    fake_dns: Option<Arc<crate::fakedns::Pool>>,
}

pub(super) struct KernelActivation<'a> {
    source_graph: Option<ProtectedGraph>,
    kernel: &'a mut Kernel,
    config: Value,
    display_names: DisplayNames,
    capture: Option<Plan>,
    previous: PreviousRuntime,
    capture_settings: Vec<crate::system_settings::Request>,
    checkpoint: PathBuf,
    bootstrap_hosts: Option<Value>,
    retained_adapter: Option<crate::tun::RetainedAdapter>,
    plan: ActivationPlan,
    kind: ActivationKind,
    resource_config: Value,
    resources: Option<crate::resources::View>,
    resource_report: crate::resource_rules::Report,
}
impl<'a> KernelActivation<'a> {
    pub(super) fn new(
        kernel: &'a mut Kernel,
        input: ActivateInput,
        source_graph: Option<ProtectedGraph>,
        capture_settings: Vec<crate::system_settings::Request>,
        kind: ActivationKind,
    ) -> Self {
        let previous = PreviousRuntime {
            generation: kernel.generation,
            revision: kernel.revision(),
            profile: kernel.profile.clone(),
            was_running: kernel.core.is_some(),
            wanted_running: kernel.recovery.wants_running(),
            sharing_native: kernel.tun.sharing_intent(),
            bootstrap: kernel
                .profile
                .as_ref()
                .filter(|p| crate::tun::uses_tun(&p.config))
                .and(kernel.control.as_ref())
                .and_then(|control| control.config["dns"].get("hosts"))
                .cloned(),
            fake_dns: kernel.fake_dns.clone(),
        };
        let checkpoint = kernel
            .profile_path
            .with_file_name("activation-rollback.json");
        Self {
            source_graph,
            kernel,
            resource_config: input.config.clone(),
            resources: None,
            resource_report: crate::resource_rules::Report::default(),
            config: input.config,
            display_names: input.display_names,
            capture: input.capture,
            previous,
            capture_settings,
            checkpoint,
            bootstrap_hosts: None,
            retained_adapter: None,
            plan: ActivationPlan::Replace(RestartMode::Reconfigure),
            kind,
        }
    }
    fn validate_resources(&mut self) -> Result<crate::resource_rules::Projection> {
        use ActivationKind::*;
        let saved = self
            .previous
            .profile
            .as_ref()
            .and_then(|p| p.resources.as_ref());
        let kernel = &mut self.kernel;
        let validate = |kernel: &Kernel, projection: &crate::resource_rules::Projection| {
            validate_core(&kernel.exe, kernel.identity(), projection)
        };
        // A normal subscription refresh owns outbound settings only. Recovery
        // likewise uses the committed geodata, even with a deferred download.
        if saved.is_none() || !matches!(self.kind, Recover | RefreshOutbounds) {
            let guard = matches!(self.kind, Restart | RefreshResources);
            let candidate = kernel
                .resources
                .prepare_view(&self.config, saved, guard)
                .and_then(|(view, projection)| {
                    validate(kernel, &projection)?;
                    Ok((view, projection))
                });
            match candidate {
                Ok((view, projection)) => {
                    self.resources = view;
                    return Ok(projection);
                }
                Err(error) if self.kind == Restart && saved.is_some() => {
                    kernel.resource_reload = Some(ResourceReload::failed(
                        kernel.resources.generation(),
                        error,
                        Instant::now(),
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        let projection = kernel.resources.project_saved(&self.config, saved)?;
        validate(kernel, &projection)?;
        self.resources = saved.cloned();
        Ok(projection)
    }
    fn restore_profile(&mut self) -> Result<()> {
        if self.kernel.revision() != self.previous.revision {
            let revision = advance_revision(self.kernel.revision())?;
            if let Some(mut profile) = self.previous.profile.clone() {
                profile.revision = revision;
                storage::write(&self.kernel.profile_path, &profile)?;
                self.kernel.profile = Some(profile);
            } else {
                storage::write(
                    &self
                        .kernel
                        .profile_path
                        .with_file_name("revision-floor.json"),
                    &revision,
                )?;
                storage::remove(&self.kernel.profile_path)?;
                self.kernel.empty_revision = revision;
                self.kernel.profile = None;
            }
            self.kernel.statistics.revision(revision);
            self.kernel.changed("config.rolledBack");
        } else if let (Some(old), Some(current)) =
            (&self.previous.profile, &mut self.kernel.profile)
        {
            // Resource-only changes keep the authored revision.
            if current.resources != old.resources {
                storage::write(&self.kernel.profile_path, old)?;
                *current = old.clone();
            }
        }
        if !self.previous.wanted_running {
            self.kernel.recovery.stop()?;
        }
        Ok(())
    }
    fn finish_restore(&mut self) -> Result<()> {
        self.kernel.events.routing.revision(self.kernel.revision());
        if let Some(previous) = self
            .kernel
            .profile
            .as_ref()
            .filter(|_| self.kind != ActivationKind::Rebuild)
        {
            self.kernel
                .proxy
                .reapply(&self.capture_settings, &previous.config)?;
            self.kernel.changed("system.captureChanged");
        }
        if self.kernel.core_state == CoreState::Running || !self.kernel.recovery.wants_running() {
            self.kernel.routing_ready()?;
        }
        storage::remove(&self.checkpoint)
    }

    fn prepare_live(&mut self) -> Result<Option<LiveUpdate>> {
        let (Some(previous), Some(control)) = (&self.previous.profile, &self.kernel.control) else {
            return Ok(None);
        };
        if !self.kind.can_reuse_runtime()
            || previous.resources != self.resources
            || !self.previous.was_running
            || self.kernel.core_state != CoreState::Running
            || self.kernel.statistics_bridge.is_none()
            || self.kernel.core_resource_generation != self.kernel.resources.generation()
            || !control.can_replace_rules(&previous.config, &self.config)
            || serde_json::to_value(&previous.capture).ok()
                != serde_json::to_value(&self.capture).ok()
            || (previous.display_names.routing.is_empty()
                && previous.display_names.routing_default.is_none())
                != (self.display_names.routing.is_empty()
                    && self.display_names.routing_default.is_none())
        {
            return Ok(None);
        }
        if self.kernel.core.as_ref().unwrap().exit_code()?.is_some() {
            return Ok(None);
        }
        let has_tun = self.config["inbounds"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["protocol"] == "tun"));
        if has_tun
            && !self
                .kernel
                .tun
                .can_keep_running(&self.config, self.capture.as_ref())?
        {
            return Ok(None);
        }
        let (mut runtime, mut session) = self.kernel.runtime_projection(
            &self.resource_config,
            &self.display_names,
            self.kernel.generation,
            advance_revision(self.kernel.revision())?,
        )?;
        if let Some(pool) = &self.kernel.fake_dns {
            pool.instrument(&mut runtime)?;
        }
        let rules = crate::tun::take_routes(&mut runtime, self.capture.as_ref(), session.as_mut())?;
        let new_main = control.routing(rules);
        // Reject unavailable control channels before saving or changing the profile.
        if let Err(error) = control.prepare(&self.kernel.exe, self.kernel.identity(), &new_main) {
            if matches!(error.code.as_str(), "LIVE_UNSUPPORTED" | "LIVE_UPDATE") {
                return Ok(None);
            }
            return Err(error);
        }
        Ok(Some(LiveUpdate {
            old_main: control.config["routing"].clone(),
            new_main,
            session,
            attempted: false,
        }))
    }
}
impl crate::activation::Activation for KernelActivation<'_> {
    fn action(&self) -> &'static str {
        self.kernel
            .lifecycle
            .as_ref()
            .map(|p| p.action())
            .unwrap_or("Apply")
    }
    fn validate(&mut self) -> Result<()> {
        self.kernel.progress(crate::lifecycle::Stage::Validate);
        crate::tun::validate(&self.config)?;
        let projection = self.validate_resources()?;
        self.resource_config = projection.config;
        self.resource_report = projection.report;
        // Native preflight can finish a previous owned recovery. Reject malformed
        // candidates before that recovery has any Windows side effects.
        self.kernel
            .tun
            .preflight(&self.config, self.capture.as_ref())?;
        let same_assets = self
            .previous
            .profile
            .as_ref()
            .is_some_and(|p| p.resources == self.resources);
        let rename_only = same_assets
            && self.kind.can_reuse_runtime()
            && self.previous.was_running
            && self.kernel.core_state == CoreState::Running
            && self
                .kernel
                .core
                .as_ref()
                .is_some_and(|core| matches!(core.exit_code(), Ok(None)))
            && self.kernel.core_resource_generation == self.kernel.resources.generation()
            && self.previous.profile.as_ref().is_some_and(|previous| {
                crate::live::same_except_adapter_names(&previous.config, &self.config)
                    && serde_json::to_value(&previous.capture).ok()
                        == serde_json::to_value(&self.capture).ok()
                    && serde_json::to_value(&previous.display_names).ok()
                        == serde_json::to_value(&self.display_names).ok()
            })
            && self
                .kernel
                .tun
                .can_replace(&self.config, self.capture.as_ref())?;
        self.plan = if rename_only {
            ActivationPlan::Rename { attempted: false }
        } else if let Some(live) = self.prepare_live()? {
            ActivationPlan::Rules(Box::new(live))
        } else {
            // Live resource proofs decide retention even if the main core died.
            // A process-state flag cannot invalidate healthy TUN/ICS ownership.
            let network = if self
                .kernel
                .needs_capture_retirement_to_resolve(&self.resource_config)?
            {
                RestartMode::Rebootstrap
            } else {
                self.bootstrap_hosts = crate::tun::bootstrap_hosts(&self.resource_config)?;
                if self
                    .kernel
                    .tun
                    .can_replace(&self.config, self.capture.as_ref())?
                {
                    RestartMode::PreserveNetwork
                } else {
                    RestartMode::Reconfigure
                }
            };
            ActivationPlan::Replace(network)
        };
        // Check new sockets without interrupting the old core. A changed wildcard
        // can overlap an owned socket; check it again after stopping, with rollback.
        let owned = if self.previous.was_running {
            self.previous
                .profile
                .as_ref()
                .map(|p| listener_endpoints(&p.config))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        for endpoint in listener_endpoints(&self.config) {
            if !owned.iter().any(|old| old.overlaps(endpoint)) {
                check_endpoint(endpoint)?;
            }
        }
        Ok(())
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.kernel.progress(crate::lifecycle::Stage::Checkpoint);
        require_recovered(&self.kernel.profile_path)?;
        // Reserve the rollback revision before disturbing a working runtime.
        advance_revision(advance_revision(self.kernel.revision())?)?;
        storage::write(
            &self.checkpoint,
            &Checkpoint {
                previous: self.previous.profile.clone(),
                next_revision: advance_revision(self.kernel.revision())?,
                restore_stopped: self.kind == ActivationKind::Rebuild,
            },
        )
    }
    fn stop(&mut self) -> Result<()> {
        if self.kind == ActivationKind::Rebuild {
            // The contingency already discarded the old runtime and adapters.
            return Ok(());
        }
        let ActivationPlan::Replace(network) = self.plan else {
            return Ok(());
        };
        self.kernel.network.cancel();
        if network != RestartMode::PreserveNetwork {
            self.retained_adapter = self
                .kernel
                .tun
                .retain_adapter(&self.config, self.capture.as_ref());
        }
        let sharing = if self.capture.as_ref().is_some_and(|p| p.sharing_disabled)
            || (self
                .previous
                .profile
                .as_ref()
                .and_then(|p| p.capture.as_ref())
                .is_some_and(|p| p.tun_sharing.is_some())
                && self
                    .capture
                    .as_ref()
                    .is_none_or(|p| p.tun_sharing.is_none()))
        {
            SharingExit::Disable
        } else {
            SharingExit::Suspend
        };
        self.kernel.retire_core(
            if self.kind.runtime_only() && self.kernel.protection.recovering_capture() {
                Retirement::Resume(network, sharing)
            } else {
                Retirement::Replace(network, sharing)
            },
        )?;
        if network == RestartMode::Rebootstrap {
            if let Some(adapter) = &self.retained_adapter {
                adapter.park()?;
            }
        }
        Ok(())
    }
    fn apply(&mut self) -> Result<()> {
        if self.kind.runtime_only() {
            if let Some(profile) = &mut self.kernel.profile {
                if profile.resources != self.resources {
                    let mut next = profile.clone();
                    next.resources = self.resources.take();
                    storage::write(&self.kernel.profile_path, &next)?;
                    *profile = next;
                }
            }
            return Ok(());
        }
        self.kernel.progress(crate::lifecycle::Stage::SaveProfile);
        let profile = Profile {
            resources: self.resources.take(),
            source_graph: self.source_graph.clone(),
            owner_sid: self.kernel.owner.clone(),
            revision: advance_revision(self.kernel.revision())?,
            hash: profile_hash(&self.config, self.capture.as_ref()),
            capture: self.capture.clone(),
            config: self.config.clone(),
            display_names: self.display_names.clone(),
        };
        storage::write(&self.kernel.profile_path, &profile)?;
        self.kernel.profile = Some(profile);
        self.kernel.changed("config.applied");
        Ok(())
    }
    fn start(&mut self) -> Result<()> {
        if let ActivationPlan::Rename { attempted } = &mut self.plan {
            self.kernel
                .progress(crate::lifecycle::Stage::RenameAdapters);
            *attempted = true;
            self.kernel
                .tun
                .rename(&self.config, self.capture.as_ref())?;
            self.kernel.statistics.revision(self.kernel.revision());
            self.kernel.changed("tun.renamed");
            return Ok(());
        }
        if let ActivationPlan::Rules(live) = &mut self.plan {
            self.kernel.progress(crate::lifecycle::Stage::UpdateRules);
            self.kernel.events.routing.live(live.session.take());
            live.attempted = true;
            let control = self.kernel.control.as_ref().unwrap();
            control.call(
                &self.kernel.exe,
                self.kernel.identity(),
                Some(&live.new_main),
            )?;
            self.kernel
                .control
                .as_mut()
                .unwrap()
                .commit(live.new_main.clone());
            self.kernel.statistics_bridge.as_mut().unwrap().config =
                self.kernel.control.as_ref().unwrap().config.clone();
            self.kernel.statistics.revision(self.kernel.revision());
            self.kernel.changed("core.rulesUpdated");
            return Ok(());
        }
        let ActivationPlan::Replace(network) = self.plan else {
            unreachable!("in-place activation returned above")
        };
        if self.kind == ActivationKind::Rebuild {
            return self.kernel.start_core_without_app_barrier(
                self.bootstrap_hosts.take(),
                None,
                network,
            );
        }
        self.kernel.start_core_with_runtime(
            self.bootstrap_hosts.take(),
            self.retained_adapter.take(),
            network,
        )
    }
    fn proxy(&mut self) -> Result<()> {
        self.kernel.progress(crate::lifecycle::Stage::ApplySettings);
        self.kernel
            .proxy
            .reapply(&self.capture_settings, &self.config)?;
        self.kernel.changed("system.captureChanged");
        Ok(())
    }
    fn commit(&mut self) -> Result<()> {
        self.kernel.progress(crate::lifecycle::Stage::Commit);
        self.kernel.recovery.healthy(Instant::now())?;
        self.kernel.routing_ready()?;
        storage::remove(&self.checkpoint)?;
        self.kernel.profile_recovery = None;
        self.kernel.resource_issues = self.resource_report.clone();
        self.kernel.resource_issues_generation = self.kernel.core_resource_generation;
        self.kernel.events.routing.revision(self.kernel.revision());
        self.kernel.changed("config.recoveryCompleted");
        Ok(())
    }
    fn restore(&mut self) -> Result<()> {
        if let Some(progress) = &mut self.kernel.lifecycle {
            progress.recover();
        }
        // A failed guard/pre-retirement operation has not disturbed this
        // generation. Prove the old runtime instead of restarting it to roll back.
        if matches!(self.plan, ActivationPlan::Replace(_))
            && self.previous.was_running
            && self.kernel.generation == self.previous.generation
        {
            if let Some(previous) = &self.previous.profile {
                if self
                    .kernel
                    .profile
                    .as_ref()
                    .is_some_and(|p| p.hash == previous.hash)
                    && self
                        .kernel
                        .healthy_runtime(&previous.config, previous.capture.as_ref())
                        .unwrap_or(false)
                {
                    self.kernel.routing_ready()?;
                    return storage::remove(&self.checkpoint);
                }
            }
        }
        let plan = std::mem::replace(
            &mut self.plan,
            ActivationPlan::Replace(RestartMode::Reconfigure),
        );
        let network = match &plan {
            ActivationPlan::Replace(network) => *network,
            _ => RestartMode::Reconfigure,
        };
        if let ActivationPlan::Rename { attempted } = &plan {
            let previous = self.previous.profile.as_ref().unwrap();
            let renamed = if *attempted {
                self.kernel
                    .tun
                    .rename(&previous.config, previous.capture.as_ref())
            } else {
                Ok(())
            };
            if renamed.is_ok() {
                self.restore_profile()?;
                return self.finish_restore();
            }
        }
        if let ActivationPlan::Rules(live) = plan {
            let recovered: Result<()> = if !live.attempted {
                Ok(())
            } else {
                (|| {
                    let control = self.kernel.control.as_ref().unwrap();
                    control.call(
                        &self.kernel.exe,
                        self.kernel.identity(),
                        Some(&live.old_main),
                    )?;
                    self.kernel
                        .control
                        .as_mut()
                        .unwrap()
                        .commit(live.old_main.clone());
                    self.kernel.statistics_bridge.as_mut().unwrap().config =
                        self.kernel.control.as_ref().unwrap().config.clone();
                    Ok(())
                })()
            };
            if recovered.is_ok() {
                self.restore_profile()?;
                if live.attempted {
                    self.kernel.events.routing.rollback_live();
                }
                return self.finish_restore();
            }
            // A dead control core cannot prove rollback. Use full guarded recovery.
        }
        // A stop error can mean a proxy conflict: stop the owned child, preserve external settings,
        // restore the profile, then report recovery needing attention instead of clobbering them.
        self.retained_adapter = None;
        self.kernel.network.cancel();
        let previous_shared = self.previous.was_running
            && self
                .previous
                .profile
                .as_ref()
                .and_then(|p| p.capture.as_ref())
                .is_some_and(|p| p.tun_sharing.is_some());
        let sharing = if previous_shared {
            SharingExit::Suspend
        } else if self.previous.sharing_native == crate::tun::sharing::NativeIntent::Disabled {
            SharingExit::Disable
        } else {
            SharingExit::Suspend
        };
        let stop = self
            .kernel
            .retire_core(if self.kind == ActivationKind::Rebuild {
                Retirement::Stop(SharingExit::Suspend)
            } else {
                Retirement::Replace(network, sharing)
            });
        self.kernel.fake_dns = self.previous.fake_dns.clone();
        let restored = (|| {
            self.restore_profile()?;
            if !self.previous.was_running
                || self
                    .previous
                    .profile
                    .as_ref()
                    .and_then(|p| p.capture.as_ref())
                    .is_none_or(|p| p.tun_sharing.is_none())
            {
                self.kernel
                    .tun
                    .restore_sharing_intent(self.previous.sharing_native)?;
            }
            if self.previous.was_running {
                let hosts = self.previous.bootstrap.clone();
                if let Err(warm) = self
                    .kernel
                    .start_core_with_runtime(hosts.clone(), None, network)
                {
                    if network != RestartMode::PreserveNetwork {
                        return Err(warm);
                    }
                    self.kernel
                        .events
                        .publish("activation.recoveryFallback", json!({"code":warm.code}));
                    self.kernel.retire_core(Retirement::Replace(
                        RestartMode::Reconfigure,
                        SharingExit::Suspend,
                    ))?;
                    self.kernel.start_core_with_hosts(hosts)?;
                }
            }
            Ok(())
        })();
        let mut cleanup = Cleanup::default();
        cleanup.record("candidate retirement", stop);
        cleanup.record("previous runtime recovery", restored);
        cleanup.finish()?;
        self.finish_restore()
    }
}
