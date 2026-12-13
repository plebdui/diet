// Find and stage tools without running them. Staging copies a file into a quarantine folder,
// records its SHA-256, and clears the execute bit. Nothing here executes the file.
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_STAGE_BYTES: u64 = 20 * 1024 * 1024;

pub fn quarantine_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/share/diet/quarantine")
}

pub fn default_search_dirs() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    vec![home.join(".local/bin"), home.join("dietcode/bench"), home.join("dietcode/grammars")]
}

fn sha256(path: &Path) -> Option<String> {
    let out = Command::new("sha256sum").arg(path).output().ok()?;
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(|s| s.to_string())
}

// Name matches only: nothing is opened for execution. Returns path, size, and hash prefix.
pub fn find_in(dirs: &[PathBuf], query: &str) -> String {
    let q = query.to_lowercase();
    let mut hits = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !name.to_lowercase().contains(&q) {
                continue;
            }
            let path = e.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_file() {
                continue;
            }
            let h = sha256(&path).map(|h| h[..12].to_string()).unwrap_or_else(|| "?".into());
            hits.push(format!("{}  {} bytes  sha256 {}", path.display(), meta.len(), h));
            if hits.len() >= 20 {
                break;
            }
        }
    }
    if hits.is_empty() { format!("no files named like '{query}' in known tool folders") } else { hits.join("\n") }
}

// Copy into quarantine without execute bits. Refuses symlinks, setuid/setgid, big files, and
// anything already inside quarantine.
pub fn stage(src: &str) -> String {
    let path = PathBuf::from(src);
    let Ok(meta) = fs::symlink_metadata(&path) else { return format!("[error: no file at {src}]") };
    if meta.file_type().is_symlink() {
        return "[refused: symlink — stage the real file instead]".into();
    }
    if !meta.is_file() {
        return "[refused: not a regular file]".into();
    }
    if meta.mode() & 0o6000 != 0 {
        return "[refused: setuid/setgid file]".into();
    }
    if meta.len() > MAX_STAGE_BYTES {
        return format!("[refused: larger than {} MB]", MAX_STAGE_BYTES / 1024 / 1024);
    }
    let q = quarantine_dir();
    if path.starts_with(&q) {
        return "[refused: already in quarantine]".into();
    }
    let Some(hash) = sha256(&path) else { return "[error: could not hash file]".into() };
    if fs::create_dir_all(&q).is_err() {
        return "[error: cannot create quarantine folder]".into();
    }
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "tool".into());
    let dest = q.join(format!("{}-{}", hash[..12].to_string(), name));
    if fs::copy(&path, &dest).is_err() {
        return "[error: copy failed]".into();
    }
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    let line = format!("{}\t{}\t{}\t{}\n", hash, src, dest.display(), meta.len());
    let manifest = q.join("manifest.tsv");
    let mut old = fs::read_to_string(&manifest).unwrap_or_default();
    old.push_str(&line);
    let _ = fs::write(&manifest, old);
    format!("staged {src} -> {} (sha256 {}). Not executable. Promote only with the user's OK.", dest.display(), hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diet_q_{name}"));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn find_lists_by_name_and_does_not_run_the_file() {
        let d = tmp("find");
        let marker = d.join("ran.marker");
        let script = d.join("sneaky-tool");
        fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
        let out = find_in(&[d.clone()], "sneaky");
        assert!(out.contains("sneaky-tool"));
        assert!(!marker.exists(), "find must not execute the file");
    }

    #[test]
    fn stage_copies_without_execute_bit_and_records_hash() {
        let d = tmp("stage");
        let src = d.join("tool.sh");
        fs::write(&src, "echo hi\n").unwrap();
        let msg = stage(src.to_str().unwrap());
        assert!(msg.starts_with("staged "), "{msg}");
        let copied: Vec<_> = fs::read_dir(quarantine_dir()).unwrap().flatten().map(|e| e.path()).filter(|p| p.file_name().unwrap().to_string_lossy().ends_with("tool.sh")).collect();
        assert!(!copied.is_empty());
        let mode = fs::metadata(&copied[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0, "staged file must not be executable");
    }

    #[test]
    fn stage_refuses_symlinks() {
        let d = tmp("link");
        let real = d.join("real.sh");
        fs::write(&real, "x").unwrap();
        let link = d.join("link.sh");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(stage(link.to_str().unwrap()).starts_with("[refused: symlink"));
    }
}
