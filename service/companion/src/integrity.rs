use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    files: BTreeMap<String, String>,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(crate) fn verified(name: &str) -> io::Result<PathBuf> {
    if name == "timezone/wayrill-timezone.exe" {
        if let Some(root) = installed_root() {
            return checked_path(&root, "Service/timezone/wayrill-timezone.exe");
        }
    }
    verified_from(&runtime()?, name)
}

pub(crate) fn desktop() -> io::Result<PathBuf> {
    if let Some(root) = installed_root() {
        return checked_path(&root, "wayrill.exe");
    }
    let root = runtime()?.canonicalize()?;
    let manifest = load(&root)?;
    // The normal installation needs its sibling tools and service files.
    // Portable packages still launch the copy in the protected runtime.
    if let Some(program_files) = crate::desktop::program_files() {
        let installed = program_files.join("Wayrill");
        if std::fs::symlink_metadata(&installed)
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        {
            if let Ok(path) = installed
                .canonicalize()
                .and_then(|root| verify_file(&root, &manifest, "wayrill.exe"))
            {
                return Ok(path);
            }
        }
    }
    verify_file(&root, &manifest, "wayrill.exe")
}

fn installed_root() -> Option<PathBuf> {
    let program_files = crate::desktop::program_files()?.canonicalize().ok()?;
    let host = checked_path(&program_files, "Wayrill/Service/wayrill-companion.exe").ok()?;
    if std::env::current_exe().ok()?.canonicalize().ok()? == host {
        Some(program_files.join("Wayrill"))
    } else {
        None
    }
}

fn runtime() -> io::Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid("Companion runtime has no parent directory."))
}

fn load(root: &Path) -> io::Result<Manifest> {
    let manifest_path = root.join("binaries.json");
    let metadata = std::fs::symlink_metadata(&manifest_path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || metadata.len() > 4096 {
        return Err(invalid("Invalid Companion integrity manifest file."));
    }
    let manifest: Manifest = serde_json::from_reader(File::open(manifest_path)?)
        .map_err(|_| invalid("Invalid Companion integrity manifest."))?;
    if manifest.version != 1 {
        return Err(invalid("Unsupported Companion integrity manifest."));
    }
    Ok(manifest)
}

fn checked_path(root: &Path, name: &str) -> io::Result<PathBuf> {
    let path = root.join(name);
    for part in path.ancestors().take_while(|part| *part != root) {
        if std::fs::symlink_metadata(part)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid("Companion helper is a reparse point."));
        }
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(root) {
        return Err(invalid("Companion helper escapes its runtime directory."));
    }
    if !canonical.is_file() {
        return Err(invalid("Companion helper is not a file."));
    }
    Ok(canonical)
}

fn verify_file(root: &Path, manifest: &Manifest, name: &str) -> io::Result<PathBuf> {
    let expected = manifest
        .files
        .get(name)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Companion helper is not registered."))?;
    let canonical = checked_path(root, name)?;
    if sha256(&canonical)?.eq_ignore_ascii_case(expected) {
        Ok(canonical)
    } else {
        Err(invalid("Companion helper failed its integrity check."))
    }
}

pub(crate) fn verified_from(root: &Path, name: &str) -> io::Result<PathBuf> {
    if !matches!(name, "wayrill.exe" | "timezone/wayrill-timezone.exe") {
        return Err(invalid("Unknown Companion helper."));
    }
    let root = root.canonicalize()?;
    let manifest = load(&root)?;
    verify_file(&root, &manifest, name)
}
