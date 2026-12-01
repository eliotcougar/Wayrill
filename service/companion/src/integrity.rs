use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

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
    verified_from(&runtime()?, name)
}

fn runtime() -> io::Result<PathBuf> {
    std::env::current_exe()?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| invalid("Companion runtime has no parent directory."))
}

fn load(root: &Path) -> io::Result<Manifest> {
    let root = root.canonicalize()?;
    let manifest_path = root.join("binaries.json");
    if std::fs::symlink_metadata(&manifest_path)?
        .file_type()
        .is_symlink()
    {
        return Err(invalid("Companion integrity manifest is a reparse point."));
    }
    let manifest: Manifest = serde_json::from_reader(File::open(manifest_path)?)
        .map_err(|_| invalid("Invalid Companion integrity manifest."))?;
    if manifest.version != 1 {
        return Err(invalid("Unsupported Companion integrity manifest."));
    }
    Ok(manifest)
}

fn verify_file(root: &Path, manifest: &Manifest, name: &str) -> io::Result<PathBuf> {
    let expected = manifest
        .files
        .get(name)
        .filter(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Companion helper is not registered."))?;
    let path = root.join(name);
    if std::fs::symlink_metadata(&path)?.file_type().is_symlink() {
        return Err(invalid("Companion helper is a reparse point."));
    }
    let canonical = path.canonicalize()?;
    if !canonical.starts_with(&root) || canonical.parent().is_none() {
        return Err(invalid("Companion helper escapes its runtime directory."));
    }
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

pub(crate) fn verified_timezone() -> io::Result<PathBuf> {
    verified_timezone_from(&runtime()?)
}

pub(crate) fn verified_timezone_from(root: &Path) -> io::Result<PathBuf> {
    let root = root.canonicalize()?;
    let manifest = load(&root)?;
    let executable = verify_file(&root, &manifest, "timezone/wayrill-timezone.exe")?;
    let asset = verify_file(&root, &manifest, "timezone/asset.txt")?;
    let name = std::fs::read_to_string(asset)?;
    let name = name.trim();
    name
        .strip_prefix("wayrill-timezone-")
        .and_then(|value| value.strip_suffix(".dll"))
        .filter(|value| value.len() == 16 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("Invalid Companion timezone asset."))?;
    verify_file(&root, &manifest, &format!("timezone/{name}"))?;
    Ok(executable)
}
