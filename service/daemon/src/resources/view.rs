//! Two asset slots share the profile's existing commit and rollback boundary.
//! The resource updater only writes the download directory. Only a serialized
//! profile replacement may populate the slot the committed profile doesn't own.
use super::*;
use crate::resource_rules::{resolve_aliases, Projection};
use std::os::windows::fs::MetadataExt;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Slot {
    A,
    B,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct View {
    slot: Slot,
    pub generation: u64,
    aliases: BTreeMap<String, String>,
    files: BTreeMap<String, String>,
}

impl Slot {
    fn directory(self, assets: &Path) -> Result<PathBuf> {
        let root = assets.join(match self {
            Self::A => ".wayrill-runtime-a",
            Self::B => ".wayrill-runtime-b",
        });
        match fs::create_dir(&root) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(ApiError::io("Create routing resource directory", e)),
        }
        let info = fs::symlink_metadata(&root)
            .map_err(|e| ApiError::io("Inspect routing resource directory", e))?;
        if !info.is_dir() || info.file_attributes() & 0x400 != 0 {
            return Err(invalid("Invalid routing resource directory."));
        }
        Ok(root)
    }
}

impl Manager {
    pub(crate) fn project_fragment(
        &mut self,
        config: &Value,
        saved: Option<&View>,
    ) -> Result<Projection> {
        let Some(view) = saved else {
            return self.project(config);
        };
        let root = view.slot.directory(&self.assets)?;
        self.catalogues.project(
            &root,
            &resolve_aliases(config, &view.aliases),
            view.generation,
        )
    }

    pub(crate) fn project_saved(
        &mut self,
        config: &Value,
        saved: Option<&View>,
    ) -> Result<Projection> {
        let projected = self.project_fragment(config, saved)?;
        if saved.is_some_and(|view| projected.files != view.files) {
            return Err(invalid(
                "The saved routing resource files changed. Apply the graph again.",
            ));
        }
        Ok(projected)
    }

    pub(crate) fn prepare_view(
        &mut self,
        config: &Value,
        previous: Option<&View>,
        guard_selectors: bool,
    ) -> Result<(Option<View>, Projection)> {
        let state = self.reconciled_state()?;
        let generation = state.stored.generation;
        let aliases = state.stored.file_aliases.clone();
        drop(state);
        let candidate = self.catalogues.project(
            &self.assets,
            &resolve_aliases(config, &aliases),
            generation,
        )?;
        if candidate.files.is_empty() {
            return Ok((None, candidate));
        }
        if guard_selectors && previous.is_some() && !candidate.missing.is_empty() {
            let prior = self.project_saved(config, previous)?;
            if let Some((file, group)) = candidate
                .missing
                .iter()
                .find(|key| !prior.missing.contains(*key))
            {
                return Err(invalid(&format!("The update removed group {group} from {file}. The previous resource files were kept.")));
            }
        }
        if let Some(old) = previous.filter(|v| v.files == candidate.files) {
            let view = View {
                slot: old.slot,
                files: candidate.files.clone(),
                generation,
                aliases: aliases.clone(),
            };
            if let Ok(projected) = self.project_saved(config, Some(&view)) {
                return Ok((Some(view), projected));
            }
            // An explicit Apply can also repair a damaged copy.
        }
        let slot = match previous.map(|v| v.slot) {
            Some(Slot::A) => Slot::B,
            _ => Slot::A,
        };
        let root = slot.directory(&self.assets)?;
        self.catalogues.forget_directory(&root);
        // Never write through a stale link. Partial candidates are disposable.
        let stage = || -> std::io::Result<()> {
            for item in fs::read_dir(&root)? {
                let item = item?;
                if item.file_name().to_str().is_some_and(valid_name) {
                    fs::remove_file(item.path())?;
                }
            }
            for name in candidate.files.keys() {
                let mut input = fs::File::open(self.assets.join(name))?;
                let mut output = fs::File::create_new(root.join(name))?;
                std::io::copy(&mut input, &mut output)?;
                output.sync_all()?;
            }
            Ok(())
        };
        stage().map_err(|e| ApiError::io("Save routing resource files", e))?;
        let view = View {
            slot,
            files: candidate.files,
            generation,
            aliases,
        };
        let projected = self.project_saved(config, Some(&view))?;
        Ok((Some(view), projected))
    }
}
