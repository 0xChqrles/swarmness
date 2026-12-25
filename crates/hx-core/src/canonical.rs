//! Deterministic hashing, canonical JSON serialization, and artifact directory hashing.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{HxCoreError, Result};

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Returns `true` if `s` is a valid 64-character lowercase hexadecimal SHA-256 string.
pub fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Serializes any `serde_json::Value` to compact canonical JSON with all object
/// keys recursively sorted in UTF-8 lexicographical order.
///
/// This is independent of `serde_json`'s `preserve_order` feature so workspace
/// feature unification can never disturb byte-for-byte determinism.
pub fn to_canonical_json(value: &Value) -> Result<String> {
    let mut out = String::new();
    write_canonical_value(value, &mut out)?;
    Ok(out)
}

fn write_canonical_value(value: &Value, out: &mut String) -> Result<()> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if f == 0.0 && n.is_f64() {
                    // Normalize -0.0 to 0.0.
                    out.push_str("0.0");
                    return Ok(());
                }
            }
            out.push_str(&serde_json::to_string(n)?);
        }
        Value::String(s) => {
            out.push_str(&serde_json::to_string(s)?);
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_value(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            out.push('{');
            for (idx, (k, v)) in sorted.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k)?);
                out.push(':');
                write_canonical_value(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Builds the deterministic manifest and computes the artifact hash of `dir`.
///
/// Per spec `02-data-model.md` §2:
/// "SHA-256 over the sorted list of `relative path, executable bit, SHA-256 of content`."
///
/// Refuses symlinks and non-regular special files so an artifact hash always
/// represents a self-contained directory tree.
pub fn build_artifact_manifest(dir: &Path) -> Result<(String, Vec<u8>)> {
    let meta = fs::symlink_metadata(dir).map_err(|e| HxCoreError::io_path(dir, e))?;
    if !meta.is_dir() {
        return Err(HxCoreError::PackValidation(format!(
            "artifact path is not a directory: {}",
            dir.display()
        )));
    }

    let mut entries: Vec<(String, bool, String)> = Vec::new();
    collect_files_recursive(dir, dir, &mut entries)?;
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut manifest = String::new();
    for (rel_path, is_exec, file_hash) in &entries {
        manifest.push_str(rel_path);
        manifest.push('\t');
        manifest.push(if *is_exec { '1' } else { '0' });
        manifest.push('\t');
        manifest.push_str(file_hash);
        manifest.push('\n');
    }

    let manifest_bytes = manifest.into_bytes();
    let hash = sha256_hex(&manifest_bytes);
    Ok((hash, manifest_bytes))
}

/// Computes the deterministic SHA-256 artifact hash of a directory.
pub fn compute_artifact_hash(dir: &Path) -> Result<String> {
    let (hash, _) = build_artifact_manifest(dir)?;
    Ok(hash)
}

fn collect_files_recursive(
    root: &Path,
    current: &Path,
    entries: &mut Vec<(String, bool, String)>,
) -> Result<()> {
    let mut read_entries = Vec::new();
    for entry in fs::read_dir(current).map_err(|e| HxCoreError::io_path(current, e))? {
        let entry = entry.map_err(|e| HxCoreError::io_path(current, e))?;
        read_entries.push(entry.path());
    }
    read_entries.sort();

    for path in read_entries {
        let meta = fs::symlink_metadata(&path).map_err(|e| HxCoreError::io_path(&path, e))?;
        let file_type = meta.file_type();
        if file_type.is_symlink() {
            return Err(HxCoreError::PackValidation(format!(
                "symbolic link not allowed in artifact directory: {}",
                path.display()
            )));
        }
        if file_type.is_dir() {
            collect_files_recursive(root, &path, entries)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| HxCoreError::PackValidation(format!("relative path error: {e}")))?;
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let bytes = fs::read(&path).map_err(|e| HxCoreError::io_path(&path, e))?;
            let file_hash = sha256_hex(&bytes);
            let is_exec = is_executable_metadata(&meta);
            entries.push((rel_str, is_exec, file_hash));
        } else {
            return Err(HxCoreError::PackValidation(format!(
                "special file not allowed in artifact directory: {}",
                path.display()
            )));
        }
    }

    Ok(())
}

#[cfg(unix)]
pub(crate) fn is_executable_metadata(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    (meta.permissions().mode() & 0o111) != 0
}

#[cfg(not(unix))]
pub(crate) fn is_executable_metadata(_meta: &fs::Metadata) -> bool {
    false
}
