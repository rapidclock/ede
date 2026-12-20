//! Folder sessions: root normalization, folder-derived names and root checks.
//!
//! A folder session is an ordinary session whose catalog record also carries a
//! [`Folder`](super::Folder). Its name is derived from the folder's final path
//! component and made unique among the profile's session names under the
//! registry lock, so two concurrent opens of the same folder receive distinct
//! names such as `src` and `src (2)`.

use super::valid_custom_name;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

/// Name used when a folder's final component is empty after cleaning.
const FALLBACK: &str = "Folder";

/// Make `path` absolute against `base` and resolve `.` and `..` lexically.
///
/// Symlinks are not resolved, so the stored root is the path the user chose.
/// `..` at the filesystem root stays at the root.
pub(crate) fn normalize_root(path: &Path, base: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut normal = PathBuf::from("/");
    for component in joined.components() {
        match component {
            Component::Normal(part) => normal.push(part),
            Component::ParentDir => {
                normal.pop();
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    normal
}

/// The display name a folder contributes before uniqueness is applied.
///
/// The root directory is `/`. Control characters become `�`, surrounding
/// whitespace is trimmed, and an empty result becomes `Folder`.
pub(crate) fn base_name(root: &Path) -> String {
    let Some(name) = root.file_name() else {
        return "/".into();
    };
    let cleaned: String = name
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        FALLBACK.into()
    } else {
        trimmed.into()
    }
}

/// The first of `base`, `base (2)`, `base (3)`, … that is a valid custom name
/// and for which `taken` returns false.
///
/// `taken` compares case-insensitively against the existing session names.
pub(crate) fn unique_name(base: &str, mut taken: impl FnMut(&str) -> bool) -> String {
    if valid_custom_name(base) && !taken(base) {
        return base.into();
    }
    (2u64..)
        .map(|number| format!("{base} ({number})"))
        .find(|candidate| valid_custom_name(candidate) && !taken(candidate))
        .expect("an unbounded suffix sequence has a free name")
}

/// Check that a folder session's root can be used: it exists, is a directory
/// (following symlinks) and can be listed.
///
/// The error is a short, user-facing reason such as `Folder not found`.
pub(crate) fn check_root(root: &Path) -> Result<(), String> {
    let reason = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => "Folder not found".to_owned(),
        io::ErrorKind::PermissionDenied => "Folder cannot be read: permission denied".to_owned(),
        io::ErrorKind::NotADirectory => "Not a folder".to_owned(),
        _ => format!("Folder cannot be read: {error}"),
    };
    let metadata = fs::metadata(root).map_err(reason)?;
    if !metadata.is_dir() {
        return Err("Not a folder".into());
    }
    fs::read_dir(root).map(drop).map_err(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    #[test]
    fn roots_are_absolute_and_lexically_normal_without_resolving_links() {
        let base = Path::new("/home/user/work");
        assert_eq!(
            normalize_root(Path::new("src/../lib/./x"), base),
            PathBuf::from("/home/user/work/lib/x")
        );
        assert_eq!(normalize_root(Path::new("."), base), PathBuf::from(base));
        assert_eq!(
            normalize_root(Path::new("/a/b/"), base),
            PathBuf::from("/a/b")
        );
        assert_eq!(
            normalize_root(Path::new("/../.."), base),
            PathBuf::from("/")
        );
        let fixture = tempfile::tempdir().unwrap();
        let target = fixture.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = fixture.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(normalize_root(&link, base), link);
    }

    #[test]
    fn base_names_clean_the_final_component() {
        assert_eq!(base_name(Path::new("/home/user/src")), "src");
        assert_eq!(base_name(Path::new("/")), "/");
        assert_eq!(base_name(Path::new("/tmp/a\u{7}b")), "a\u{fffd}b");
        assert_eq!(base_name(Path::new("/tmp/  spaced  ")), "spaced");
        assert_eq!(base_name(Path::new("/tmp/   ")), "Folder");
        let invalid = Path::new(OsStr::from_bytes(b"/tmp/caf\xe9"));
        assert_eq!(base_name(invalid), "caf\u{fffd}");
    }

    #[test]
    fn unique_names_skip_taken_and_reserved_names() {
        let taken = ["src", "SRC (2)"];
        let is_taken = |name: &str| {
            taken
                .iter()
                .any(|t| unicase::UniCase::new(*t) == unicase::UniCase::new(name))
        };
        assert_eq!(unique_name("lib", is_taken), "lib");
        assert_eq!(unique_name("Src", is_taken), "Src (3)");
        assert_eq!(unique_name("default", is_taken), "default (2)");
        assert_eq!(unique_name("Session 4", is_taken), "Session 4 (2)");
        assert_eq!(unique_name("/", is_taken), "/");
    }

    #[test]
    fn root_checks_report_missing_files_and_unreadable_folders() {
        let fixture = tempfile::tempdir().unwrap();
        assert_eq!(check_root(fixture.path()), Ok(()));
        assert_eq!(
            check_root(&fixture.path().join("missing")),
            Err("Folder not found".into())
        );
        let file = fixture.path().join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(check_root(&file), Err("Not a folder".into()));
    }
}
