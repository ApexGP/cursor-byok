//! Canonical path validation that keeps indexing and reads inside allowed source roots.

use std::path::{Component, Path, PathBuf};

use crate::{Error, Result};

pub fn canonical_source_root(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Err(Error::SourceMissing(path.to_path_buf()));
    }
    if !path.is_dir() {
        return Err(Error::SourceNotDirectory(path.to_path_buf()));
    }
    path.canonicalize().map_err(|error| Error::io(path, error))
}

/// Canonicalizes `path` and enforces that it resides inside at least one
/// directory in `allowed_roots` when `allowed_roots` is non-empty.
pub fn canonical_source_root_within(path: &Path, allowed_roots: &[PathBuf]) -> Result<PathBuf> {
    let canonical = canonical_source_root(path)?;
    if allowed_roots.is_empty() {
        return Ok(canonical);
    }
    let allowed = allowed_roots.iter().any(|root| {
        root.canonicalize()
            .ok()
            .filter(|resolved| resolved.is_dir())
            .is_some_and(|resolved| canonical.starts_with(&resolved))
    });
    if !allowed {
        return Err(Error::UnsafePath(path.to_path_buf()));
    }
    Ok(canonical)
}

/// Validates that `relative_path` stays inside `canonical_root` and resolves to
/// a canonical target within `canonical_root` (rejecting traversal and escaping symlinks).
pub fn canonical_source_file(canonical_root: &Path, relative_path: &str) -> Result<PathBuf> {
    if relative_path.is_empty() {
        return Err(Error::UnsafePath(PathBuf::from(relative_path)));
    }
    let relative = Path::new(relative_path);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(Error::UnsafePath(relative.to_path_buf()));
    }
    let root = canonical_root
        .canonicalize()
        .map_err(|error| Error::io(canonical_root, error))?;
    let candidate = root.join(relative);
    let canonical = candidate
        .canonicalize()
        .map_err(|error| Error::io(&candidate, error))?;
    if !canonical.starts_with(&root) {
        return Err(Error::UnsafePath(candidate));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn allowed_roots_accept_root_and_subdirectories() {
        let workspace = tempfile::tempdir().unwrap();
        let nested = workspace.path().join("crates/app");
        fs::create_dir_all(&nested).unwrap();
        let allowed = vec![workspace.path().to_path_buf()];

        assert_eq!(
            canonical_source_root_within(workspace.path(), &allowed).unwrap(),
            workspace.path().canonicalize().unwrap()
        );
        assert_eq!(
            canonical_source_root_within(&nested, &allowed).unwrap(),
            nested.canonicalize().unwrap()
        );
    }

    #[test]
    fn allowed_roots_reject_outside_directories_and_prefix_collisions() {
        let parent = tempfile::tempdir().unwrap();
        let workspace = parent.path().join("repo");
        let sibling_prefix = parent.path().join("repo-other");
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&sibling_prefix).unwrap();
        let allowed = vec![workspace.clone()];

        assert!(matches!(
            canonical_source_root_within(&sibling_prefix, &allowed),
            Err(Error::UnsafePath(_))
        ));
        assert!(matches!(
            canonical_source_root_within(outside.path(), &allowed),
            Err(Error::UnsafePath(_))
        ));
        let traversal = workspace.join("../repo-other");
        assert!(matches!(
            canonical_source_root_within(&traversal, &allowed),
            Err(Error::UnsafePath(_))
        ));
        assert!(matches!(
            canonical_source_root_within(&workspace, &[parent.path().join("does-not-exist")],),
            Err(Error::UnsafePath(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn allowed_roots_reject_symlinks_escaping_workspace() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let escape = workspace.path().join("escape");
        symlink(outside.path(), &escape).unwrap();

        assert!(matches!(
            canonical_source_root_within(&escape, &[workspace.path().to_path_buf()]),
            Err(Error::UnsafePath(_))
        ));
    }

    #[test]
    fn source_file_validation_allows_in_root_files_and_rejects_traversal() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join("src")).unwrap();
        fs::write(root.path().join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(outside.path().join("secret.txt"), "secret\n").unwrap();

        let canonical_root = canonical_source_root(root.path()).unwrap();
        let resolved = canonical_source_file(&canonical_root, "src/lib.rs").unwrap();
        assert_eq!(
            resolved,
            root.path().join("src/lib.rs").canonicalize().unwrap()
        );

        assert!(matches!(
            canonical_source_file(&canonical_root, "../secret.txt"),
            Err(Error::UnsafePath(_))
        ));
        assert!(matches!(
            canonical_source_file(
                &canonical_root,
                outside.path().join("secret.txt").to_str().unwrap()
            ),
            Err(Error::UnsafePath(_))
        ));
        assert!(matches!(
            canonical_source_file(&canonical_root, ""),
            Err(Error::UnsafePath(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn source_file_validation_rejects_escaping_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.rs");
        fs::write(&secret, "const SECRET: &str = \"nope\";\n").unwrap();
        symlink(&secret, root.path().join("leak.rs")).unwrap();

        let canonical_root = canonical_source_root(root.path()).unwrap();
        assert!(matches!(
            canonical_source_file(&canonical_root, "leak.rs"),
            Err(Error::UnsafePath(_))
        ));
    }
}
