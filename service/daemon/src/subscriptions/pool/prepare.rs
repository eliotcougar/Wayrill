//! Resolve a publication without mutating the library or activating routing.
//! Only resource planning briefly needs the controller. Downloads never do.
use super::*;
use crate::resources::FilePlan;

pub(super) enum Outcome {
    Preview(Value),
    Unchanged,
    Metadata(Box<Connection>),
    Prepared(Box<Delivery>),
}

pub(super) struct Delivery {
    pub pending: Pending,
    pub graph: String,
    pub config: Value,
    pub capture: Value,
    pub display_names: Value,
    pub files: Vec<(FilePlan, Vec<u8>)>,
}

// Unknown extensions are deliberately ignored. The compiler owns the opaque
// configuration sections, which the kernel validates again before activation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    graph: String,
    config: Value,
    #[serde(default)]
    capture: Value,
    #[serde(default)]
    display_names: Value,
    resources: Vec<FilePlan>,
    name: String,
    stash: String,
    catalog: Vec<Group>,
    bindings: BTreeMap<String, String>,
    pool_selection: Option<Selection>,
    #[serde(default)]
    pool_choice_names: Value,
    pool_device_settings: Option<crate::pool_device::Settings>,
    pool_routing_state: Value,
    #[serde(default)]
    pool_preference_base: Value,
}

impl Candidate {
    fn decode(value: Value) -> Result<Self> {
        let candidate: Self = serde_json::from_value(value)
            .map_err(|_| error("Invalid prepared Pool configuration."))?;
        if candidate.stash.len() > 64 * 1024 * 1024 {
            return Err(error("The combined Pool and local Stash exceeds 64 MiB."));
        }
        if candidate.catalog.len() > 500
            || candidate
                .catalog
                .iter()
                .map(|g| g.entries.len())
                .sum::<usize>()
                > 50_000
        {
            return Err(error(
                "The combined Pool and local Stash exceeds its capacity.",
            ));
        }
        Ok(candidate)
    }
}

struct Publication {
    pool_name: Option<String>,
    published_version: u64,
    digest: String,
    etag: Option<String>,
}

// The service only needs ownership and explicit app choices. Leave the rest
// of the graph to the editor's parser, even for very large profiles.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalGraph {
    pool_id: String,
    #[serde(default)]
    pool_application_bindings: Value,
}

impl Publication {
    fn verify(&self, saved: &Connection) -> Result<()> {
        if saved.published_version > self.published_version
            || (self.published_version != 0
                && saved.published_version == self.published_version
                && saved.digest != self.digest)
        {
            return Err(error(
                "The source returned an older or conflicting Pool publication.",
            ));
        }
        Ok(())
    }

    fn receipt(
        self,
        saved: &Connection,
        migration: Option<Migration>,
        verified: bool,
        runtime: &RuntimeSource,
    ) -> Outcome {
        if saved.published_version == self.published_version
            && saved.etag == self.etag
            && migration.is_none()
            && (verified || saved.routing_digest.is_none())
        {
            return Outcome::Unchanged;
        }
        let mut next = saved.clone();
        next.published_version = self.published_version;
        next.etag = self.etag;
        if let Some(migrated) = migration {
            next.preference_base = migrated.preference_base;
            next.routing_digest = Some(migrated.routing_digest);
        }
        if next.routing_digest.is_some() {
            next.verified_source = runtime.source_hash.clone();
        }
        Outcome::Metadata(Box::new(next))
    }
}

struct Migration {
    preference_base: Value,
    routing_digest: String,
}

impl Request<'_> {
    fn selection_for(&self, saved: Option<&Selection>, bundle: &Value) -> Option<Selection> {
        let mut selection = self.selection.cloned();
        let Some(default) = bundle["defaultGraph"].as_str() else {
            return selection;
        };
        if selection.is_none() && matches!(self.mode, Mode::Preview { use_defaults: true }) {
            // Following publisher defaults must not opt into new device settings.
            let layers = saved?.device_layers.clone()?;
            return Some(Selection {
                graph: default.into(),
                follow_default: true,
                device_layers: Some(layers),
                ..Default::default()
            });
        }
        if matches!(self.mode, Mode::Refresh | Mode::Preview { .. }) {
            if let Some(choice) = selection.as_mut().filter(|choice| choice.follow_default) {
                choice.graph = default.into();
            }
        }
        selection
    }
}

impl Check<'_> {
    fn fetch(&self, source: &Source, cached: Option<&Connection>) -> Result<(Publication, Value)> {
        let validator = cached.and_then(|c| c.etag.as_ref());
        let identity = if source.kind == "folder" {
            crate::native::CoreIdentity::Owner(&self.current.owner_sid)
        } else {
            crate::native::CoreIdentity::LocalService
        };
        let request = json!({"operation":"poolDownload","source":source,"etag":validator});
        let response = match worker::helper_as(&request, identity, self.stop, self.shutdown) {
            Err(error) if source.kind == "folder" && error.code == "OWNER_NOT_LOGGED_ON" => {
                worker::helper(&request, self.stop, self.shutdown)
            }
            result => result,
        }?;
        let fetched: crate::subscription_http::Fetched = serde_json::from_value(response)
            .map_err(|_| error("Invalid Pool download response."))?;
        let (bundle, version, digest) = match fetched.text {
            Some(text) => crate::pool_access::publication(&text)?,
            None => {
                let saved = cached
                    .filter(|_| validator.is_some() && fetched.etag.as_ref() == validator)
                    .ok_or_else(|| error("The Pool server returned no publication."))?;
                (Value::Null, saved.published_version, saved.digest.clone())
            }
        };
        let publication = Publication {
            pool_name: bundle["poolName"].as_str().map(str::to_owned),
            published_version: version,
            digest,
            etag: fetched.etag,
        };
        Ok((publication, bundle))
    }

    // A pre-layering receipt has a digest but no preference base. Reconstruct
    // that base only from the exact delivery the user previously accepted.
    fn verify_local(
        &self,
        saved: &Connection,
        graph: Option<&str>,
        publication: &Publication,
        bundle: &Value,
    ) -> Result<Option<Migration>> {
        let legacy = saved.preference_base.is_null();
        let state = verify_routing(
            saved,
            graph,
            (legacy && saved.digest == publication.digest).then_some(bundle),
            self.stop,
            self.shutdown,
        )?;
        Ok(legacy.then(|| Migration {
            preference_base: state["poolPreferenceBase"].clone(),
            routing_digest: digest(&state["managedRoutingState"].to_string()),
        }))
    }

    pub(super) fn prepare(&self, request: &Request<'_>, snapshot: &Snapshot) -> Result<Outcome> {
        let (recipient, _) = request.source.parts()?;
        let refresh = request.mode == Mode::Refresh;
        let preview = matches!(request.mode, Mode::Preview { .. });
        let connection = self.current.pool.as_ref();
        let graph = snapshot.applied.as_ref().map(|a| a.graph.as_str());
        let local = graph
            .and_then(|text| serde_json::from_str::<LocalGraph>(text).ok())
            .filter(|graph| graph.pool_id == recipient);
        if refresh && local.is_none() {
            return Err(ApiError::new("POOL_LOCAL_ROUTING", "Pool updates are paused because a local graph was applied. Open Edit configuration choices to resume managed routing."));
        }

        // A moved executable invalidates even a matching ETag. Reuse detection
        // when the full download confirms that the descriptors are unchanged.
        let reusable = connection.filter(|c| refresh && c.delivery_reader == DELIVERY_READER);
        let detect = |descriptors: &BTreeMap<String, Value>| {
            detect_apps(
                &snapshot.attribution,
                &self.current.owner_sid,
                descriptors,
                self.stop,
                self.shutdown,
            )
        };
        let mut relocated = None;
        if let Some(saved) = reusable {
            let apps = &saved.portable_applications;
            let detected = detect(&apps.descriptors)?;
            if apps.paths != detected_paths(&detected) {
                relocated = Some((&apps.descriptors, detected));
            }
        }
        let stable = reusable.filter(|_| relocated.is_none());
        let cached = stable.filter(|c| !c.preference_base.is_null());
        let (publication, bundle) = self.fetch(request.source, cached)?;
        let mut migration = None;
        if let Some(saved) = connection {
            publication.verify(saved)?;
            let verified = snapshot.runtime.source_hash.is_some()
                && saved.verified_source == snapshot.runtime.source_hash;
            if refresh && (!verified || saved.preference_base.is_null()) {
                migration = self.verify_local(saved, graph, &publication, &bundle)?;
            }
            if stable.is_some() && saved.digest == publication.digest {
                return Ok(publication.receipt(saved, migration, verified, &snapshot.runtime));
            }
        }
        if request
            .expected
            .as_ref()
            .and_then(|e| e.digest)
            .is_some_and(|expected| expected != publication.digest)
        {
            return Err(error(
                "The Pool changed since your review. Reopen the latest Pool choices and try again.",
            ));
        }

        let saved = connection.and_then(|c| c.selection.as_ref());
        let selection = request.selection_for(saved, &bundle);
        let same_graph = saved.map(|s| &s.graph) == selection.as_ref().map(|s| &s.graph);
        let preference_base = if same_graph {
            migration
                .as_ref()
                .map(|m| &m.preference_base)
                .or_else(|| connection.map(|c| &c.preference_base))
        } else {
            None
        };
        let mut input = json!({
            "recipient": recipient, "appliedGraph": graph,
            "capture": request.capture, "bindings": request.bindings,
            "poolSelection": selection, "poolChoiceNames": connection.map(|c| &c.choice_names),
            "poolPreferenceBase": preference_base,
        });
        input["bundle"] = bundle;
        let (descriptors, detection) = if let Some((descriptors, detected)) =
            relocated.filter(|_| connection.is_some_and(|c| c.digest == publication.digest))
        {
            (descriptors.clone(), detected)
        } else if preview || input["bundle"]["extensions"]["portableExecutablesV1"] == true {
            input["operation"] = json!("poolInspect");
            let mut entries =
                worker::helper(&input, self.stop, self.shutdown)?["poolEntries"].take();
            let descriptors = application_descriptors(&entries, request, local.as_ref());
            let detection = detect(&descriptors)?;
            if preview {
                annotate_preview(
                    &mut entries,
                    &detection,
                    &publication.digest,
                    &snapshot.runtime,
                )?;
                return Ok(Outcome::Preview(entries));
            }
            (descriptors, detection)
        } else {
            (BTreeMap::new(), json!({}))
        };
        let apps = PortableApplications {
            descriptors,
            paths: detected_paths(&detection),
        };
        input["operation"] = json!("poolPrepare");
        input["stash"] = json!(self.current.stash.as_deref().unwrap_or(""));
        input["applicationChanges"] = json!(request.application_changes);
        input["detectedApplications"] = detection;
        input["resetPreferences"] = json!(request.reset_preferences);
        input["reconcileBindings"] = json!(refresh);
        let response = worker::helper(&input, self.stop, self.shutdown)?;
        drop(input);
        self.stage(request, publication, Candidate::decode(response)?, apps)
    }

    fn stage(
        &self,
        request: &Request<'_>,
        publication: Publication,
        candidate: Candidate,
        apps: PortableApplications,
    ) -> Result<Outcome> {
        let mut device_settings = candidate.pool_device_settings.unwrap_or_default();
        device_settings.validate()?;
        let pending = Pending {
            connection: Connection {
                source: request.source.clone(),
                name: candidate.name,
                pool_name: publication.pool_name,
                digest: publication.digest,
                etag: publication.etag,
                verified_source: None,
                checked_at: now(),
                refresh_minutes: request.refresh_minutes,
                published_version: publication.published_version,
                delivery_reader: DELIVERY_READER,
                bindings: Some(candidate.bindings),
                selection: candidate.pool_selection,
                choice_names: candidate.pool_choice_names,
                routing_digest: Some(digest(&candidate.pool_routing_state.to_string())),
                preference_base: candidate.pool_preference_base,
                device_settings,
                portable_applications: apps,
            },
            source_digest: digest(&candidate.graph),
            activation_revision: None,
            config_hash: Kernel::subscription_candidate_hash(
                &candidate.config,
                &candidate.capture,
            )?,
            stash: candidate.stash,
            catalog: candidate.catalog,
            base_version: Some(self.current.version),
        };
        let (plans, proxy) = controller(self.kernel)?
            .pool_resource_downloads(&candidate.config, candidate.resources)?;
        worker::check(self.stop, self.shutdown)?;
        let files = crate::resources::download_files(&plans, self.stop, proxy);
        worker::check(self.stop, self.shutdown)?;
        Ok(Outcome::Prepared(Box::new(Delivery {
            pending,
            graph: candidate.graph,
            config: candidate.config,
            capture: candidate.capture,
            display_names: candidate.display_names,
            files: files?,
        })))
    }
}

fn application_descriptors(
    entries: &Value,
    request: &Request<'_>,
    local: Option<&LocalGraph>,
) -> BTreeMap<String, Value> {
    entries["applications"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|app| {
            let id = app["id"].as_str()?;
            let descriptor = app.get("executable")?;
            let manual = request
                .application_changes
                .and_then(|changes| changes.get(id))
                .map_or_else(
                    || {
                        local
                            .and_then(|graph| graph.pool_application_bindings.get(id))
                            .is_some()
                    },
                    Option::is_some,
                );
            (matches!(request.mode, Mode::Preview { .. }) || !manual)
                .then(|| (id.to_owned(), descriptor.clone()))
        })
        .collect()
}

fn annotate_preview(
    preview: &mut Value,
    detection: &Value,
    digest: &str,
    runtime: &RuntimeSource,
) -> Result<()> {
    let entries = preview
        .as_object_mut()
        .ok_or_else(|| error("Invalid Pool preview."))?;
    entries.insert("digest".into(), json!(digest));
    entries.insert("revision".into(), json!(runtime.revision));
    entries.insert(
        "sourceHash".into(),
        json!(runtime.source_hash.as_deref().unwrap_or_default()),
    );
    if let Some(applications) = entries
        .get_mut("applications")
        .and_then(Value::as_array_mut)
    {
        for application in applications {
            if let Some(value) = application["id"].as_str().and_then(|id| detection.get(id)) {
                application["detection"] = value.clone();
            }
        }
    }
    Ok(())
}
