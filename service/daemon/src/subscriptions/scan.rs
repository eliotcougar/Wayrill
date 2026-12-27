//! The vault remains authoritative. Keep byte ranges into its immutable Stash
//! for planning, and checkpoint only observations until the engine folds them in.
use super::*;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{fs, ops::Range, path::Path};

pub(super) const BATCH: usize = 128;
pub(super) const WINDOW: usize = 4096;
const MAX_PROGRESS: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Document<'a> {
    version: u8,
    #[serde(borrow)]
    groups: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct EncodedGroup<'a> {
    id: String,
    #[serde(borrow)]
    entries: &'a RawValue,
}

pub(super) struct Index {
    version: u8,
    full_graph: bool,
    groups: BTreeMap<String, Section>,
}

struct Section {
    prefix: Range<usize>,
    entries: Vec<Range<usize>>,
    suffix: Range<usize>,
    identity: [u8; 32],
}

impl Index {
    fn build(source: &Library) -> Option<Self> {
        let text = source.stash.as_deref()?;
        let doc: Document = serde_json::from_str(text).ok()?;
        if !matches!(doc.version, 3 | 4) || doc.groups.len() != source.catalog.len() {
            return None;
        }
        // All raw values borrow the same validated UTF-8 document. Retaining
        // ranges avoids a second tree of credentials and preserves templates.
        let span = |s: &str| {
            let start = s.as_ptr() as usize - text.as_ptr() as usize;
            start..start + s.len()
        };
        let mut context = Sha256::new();
        for field in [&source.owner_sid, &source.test_url, &source.test_context] {
            context.update(field.as_bytes());
            context.update([0]);
        }
        let mut groups = BTreeMap::new();
        for (raw, group) in doc.groups.iter().zip(&source.catalog) {
            let encoded: EncodedGroup = serde_json::from_str(raw.get()).ok()?;
            let entries: Vec<&RawValue> = serde_json::from_str(encoded.entries.get()).ok()?;
            if encoded.id != group.id || entries.len() != group.entries.len() {
                return None;
            }
            let outer = span(raw.get());
            let inner = span(encoded.entries.get());
            let identity = context.clone().chain_update(raw.get()).finalize().into();
            groups.insert(
                encoded.id,
                Section {
                    prefix: outer.start..inner.start,
                    entries: entries.iter().map(|v| span(v.get())).collect(),
                    suffix: inner.end..outer.end,
                    identity,
                },
            );
        }
        Some(Self {
            version: doc.version,
            full_graph: source.draft.as_deref().is_some_and(graph_uses_stash),
            groups,
        })
    }
}

fn composite(kind: &str) -> bool {
    matches!(kind, "policy-group" | "proxy-chain")
}

fn graph_uses_stash(text: &str) -> bool {
    #[derive(Deserialize)]
    struct Graph {
        nodes: Vec<Node>,
    }
    #[derive(Deserialize)]
    struct Node {
        data: Data,
    }
    #[derive(Deserialize)]
    struct Data {
        kind: String,
    }
    serde_json::from_str::<Graph>(text).map_or(true, |g| {
        g.nodes.iter().any(|node| composite(&node.data.kind))
    })
}

fn index(source: &Library) -> Option<&Index> {
    source
        .scan_index
        .get_or_init(|| Index::build(source).map(Arc::new))
        .as_deref()
}

pub(super) fn plan(source: &Library, group: &Group, positions: &[usize], automatic: bool) -> Value {
    let ids: Vec<_> = positions.iter().map(|&i| &group.entries[i].id).collect();
    let stash = source.stash.as_deref().unwrap_or("");
    let compact = || {
        // Composite definitions can reference other groups. Give the planner
        // its complete dependency set whenever it might resolve one.
        let index = index(source)?;
        if index.full_graph
            || positions
                .iter()
                .any(|&i| group.entries[i].kind.as_deref().is_some_and(composite))
        {
            return None;
        }
        let section = index.groups.get(&group.id)?;
        let mut part = format!(
            r#"{{"format":"wayrill.stash","version":{},"groups":["#,
            index.version
        );
        part.push_str(&stash[section.prefix.clone()]);
        part.push('[');
        for (n, &position) in positions.iter().enumerate() {
            if n > 0 {
                part.push(',');
            }
            part.push_str(&stash[section.entries.get(position)?.clone()]);
        }
        part.push(']');
        part.push_str(&stash[section.suffix.clone()]);
        part.push_str("]}");
        Some(part)
    };
    json!({"operation":"plan","trusted":true,"groupId":group.id,"entryIds":ids,
        "skipTested":automatic,"stash":compact().as_deref().unwrap_or(stash),"graph":source.draft})
}

fn path(vault: &Path, group: &str) -> PathBuf {
    let key = crate::system_native::hex(&Sha256::digest(group.as_bytes()));
    vault.with_extension(format!("{key}.scan"))
}

pub(super) fn clear(vault: &Path, group: &str) {
    // After a successful commit the new group digest also rejects old progress.
    let _ = crate::storage::remove(&path(vault, group));
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Progress {
    identity: [u8; 32],
    pub rows: Vec<Value>,
}

impl Progress {
    fn cacheable(row: &Value) -> bool {
        matches!(
            row["health"]["status"].as_str(),
            Some("alive" | "unavailable")
        )
    }

    // Only a successfully completed probe batch can authorize a removal.
    // Leave failed entries due for a fresh probe after an interruption.
    pub fn retain_non_destructive(&mut self) {
        self.rows.retain(Self::cacheable);
    }

    pub fn open(vault: &Path, source: &Library, group: &Group) -> Self {
        let Some(section) = index(source).and_then(|i| i.groups.get(&group.id)) else {
            return Self::default();
        };
        let file = path(vault, &group.id);
        let read = || {
            if fs::metadata(&file).ok()?.len() > MAX_PROGRESS as u64 {
                return None;
            }
            let bytes = vault::crypt(&fs::read(&file).ok()?, false).ok()?;
            let mut saved: Self = serde_json::from_slice(&bytes).ok()?;
            saved.retain_non_destructive();
            (saved.identity == section.identity).then_some(saved)
        };
        // Cache loss only repeats probes. It cannot remove a server or mark a
        // scan complete. Never reuse progress against a different source load.
        read().unwrap_or_else(|| Self {
            identity: section.identity,
            rows: vec![],
        })
    }

    pub fn checkpoint(&self, vault: &Path, group: &Group) -> Result<bool> {
        if self.identity == [0; 32]
            || self.rows.len() >= WINDOW
            || !self.rows.iter().all(Self::cacheable)
        {
            return Ok(false);
        }
        let bytes = serde_json::to_vec(self)
            .map_err(|e| ApiError::io("Encode subscription progress", e))?;
        if bytes.len() > MAX_PROGRESS {
            return Ok(false);
        }
        let protected = vault::crypt(&bytes, true)?;
        if protected.len() > MAX_PROGRESS {
            return Ok(false);
        }
        crate::storage::write_bytes(&path(vault, &group.id), &protected)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription_engine::execute;

    fn source() -> Library {
        let mut library = Library::empty("owner".into());
        let mut result = execute(&json!({
            "operation":"refresh", "groupId":"wayrill:default", "stash":"",
            "text":"socks://first.example:1080#First\nsocks://second.example:1081#Second\nsocks://third.example:1082#Third"
        })).unwrap();
        library.stash = Some(result["stash"].as_str().unwrap().into());
        library.catalog = serde_json::from_value(result["catalog"].take()).unwrap();
        library
    }

    #[test]
    fn projected_plan_preserves_templates_and_uses_full_dependencies_for_composites() {
        let mut library = source();
        let mut request = plan(&library, &library.catalog[0], &[1, 2], true);
        let full = library.stash.as_deref().unwrap();
        let projected: Value = serde_json::from_str(request["stash"].as_str().unwrap()).unwrap();
        assert_eq!(
            projected["groups"][0]["entries"].as_array().unwrap().len(),
            2
        );
        let small = execute(&request).unwrap();
        assert_eq!(small["identities"].as_object().unwrap().len(), 2);
        request["stash"] = json!(full);
        assert_eq!(small, execute(&request).unwrap());
        library.catalog[0].entries[1].kind = Some("proxy-chain".into());
        assert_eq!(
            plan(&library, &library.catalog[0], &[1], true)["stash"],
            full
        );
        library.scan_index.take();
        library.draft = Some(r#"{"nodes":[{"data":{"kind":"policy-group"}}]}"#.into());
        assert_eq!(
            plan(&library, &library.catalog[0], &[2], false)["stash"],
            full
        );
    }

    #[test]
    fn checkpoint_survives_reopen_but_cannot_remove_entries_or_cross_loads() {
        let file =
            std::env::temp_dir().join(format!("scan-{}.dpapi", crate::tun::random_id().unwrap()));
        let source = source();
        vault::write(&file, &source).unwrap();
        let group = &source.catalog[0];
        let mut pending = Progress::open(&file, &source, group);
        pending
            .rows
            .push(json!({"entryId":group.entries[0].id, "health":{"status":"alive"}}));
        assert!(pending.checkpoint(&file, group).unwrap());
        let saved = vault::read(&file).unwrap().unwrap();
        assert_eq!(
            Progress::open(&file, &saved, &saved.catalog[0]).rows,
            pending.rows
        );
        pending.rows[0]["health"]["status"] = json!("dead");
        assert!(!pending.checkpoint(&file, group).unwrap());
        pending
            .rows
            .push(json!({"entryId":group.entries[1].id, "health":{"status":"alive"}}));
        pending.retain_non_destructive();
        assert_eq!(pending.rows.len(), 1);
        assert_eq!(pending.rows[0]["entryId"], group.entries[1].id);
        let mut changed = vault::read(&file).unwrap().unwrap();
        changed.stash = Some(
            changed
                .stash
                .unwrap()
                .replace("first.example", "changed.example"),
        );
        assert!(Progress::open(&file, &changed, group).rows.is_empty());
        fs::write(path(&file, &group.id), b"torn").unwrap();
        assert!(Progress::open(&file, &source, group).rows.is_empty());
        clear(&file, &group.id);
        fs::remove_file(file).unwrap();
    }
}
