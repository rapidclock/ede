//! Resolve typed components without normalizing native path traversal.

use super::{
    At, Browse, Diagnostic, EXISTS, Entry, Inspect, Kind, Mode, NOT_A_FILE, Outcome, Page, Place,
    Segment, Tint, list, scan,
};
use crate::{document::Cancellation, text::safe};
use std::{
    fs, io,
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthStr;

/// The path's root and the byte offset where editable native components begin.
struct Root {
    directory: PathBuf,
    start: usize,
}

impl Root {
    /// `home` gives the home folder when the path names it.
    fn new(
        base: &Path,
        draft: &str,
        home: impl FnOnce() -> io::Result<PathBuf>,
    ) -> io::Result<Self> {
        let (directory, start) = if draft.starts_with('/') {
            (PathBuf::from("/"), 1)
        } else if draft == "~" || draft.starts_with("~/") {
            (home()?, draft.len().min(2))
        } else {
            (base.to_owned(), 0)
        };
        Ok(Self { directory, start })
    }

    fn through(&self, draft: &str, end: usize) -> PathBuf {
        let tail = &draft[self.start..end];
        if self.directory == Path::new("/") && self.start == 1 && draft.starts_with('/') {
            PathBuf::from(&draft[..end])
        } else if tail.is_empty() {
            self.directory.clone()
        } else {
            self.directory.join(tail.trim_start_matches('/'))
        }
    }
}

/// Visit component spans by their original byte positions, skipping repeated separators.
fn components(draft: &str, start: usize) -> impl Iterator<Item = Range<usize>> {
    let mut offset = start;
    draft[start..].split('/').filter_map(move |part| {
        let begin = offset;
        offset += part.len() + 1;
        (!part.is_empty()).then_some(begin..begin + part.len())
    })
}

/// Validate the parent path one component at a time and keep its deepest readable prefix.
fn readable_prefix(
    at: &At,
    root: &Root,
    draft: &str,
    end: usize,
) -> Result<PathBuf, (Option<PathBuf>, Diagnostic)> {
    let deepest = components(&draft[..end], root.start).last().map_or_else(
        || root.directory.clone(),
        |last| root.through(draft, last.end),
    );
    // Each look at a server takes a while, and on a server the folders above
    // one that can be listed need not be listed themselves.
    if at.is_remote() && at.can_list(&deepest).is_ok() {
        return Ok(deepest);
    }
    let mut parent = root.directory.clone();
    if let Err(error) = at.can_enter(&parent) {
        return Err((None, invalid(draft, 0..root.start, &error.to_string())));
    }
    for component in components(&draft[..end], root.start) {
        let path = root.through(draft, component.end);
        let result = if path == deepest {
            at.can_list(&path)
        } else {
            at.can_enter(&path)
        };
        if let Err(error) = result {
            return Err((Some(parent), invalid(draft, component, &error.to_string())));
        }
        parent = path;
    }
    Ok(parent)
}

fn invalid(draft: &str, component: Range<usize>, reason: &str) -> Diagnostic {
    let part = safe(&draft[component.clone()]);
    let message = if part.is_empty() {
        format!("Invalid path: {reason}")
    } else if part.width() > 16 {
        format!("{reason} — {part}")
    } else {
        format!("{part}: {reason}")
    };
    Diagnostic { message, component }
}

fn advisory(page: Option<Page>, diagnostic: Option<Diagnostic>) -> Outcome {
    named(page, diagnostic, None)
}

/// An advisory result whose valid final component names `last`.
fn named(page: Option<Page>, diagnostic: Option<Diagnostic>, last: Option<Tint>) -> Outcome {
    Outcome::Draft {
        page,
        completion: None,
        diagnostic,
        message: None,
        last,
    }
}

/// Byte offset where editable components begin, without touching the
/// filesystem: after a leading `/`, after `~/`, or after a bare `~`.
fn root_start(draft: &str) -> usize {
    if draft.starts_with('/') {
        1
    } else if draft == "~" || draft.starts_with("~/") {
        draft.len().min(2)
    } else {
        0
    }
}

/// Color the components of `draft` from a check of that exact text.
///
/// `invalid` is the first component the check rejected (or the root, for an
/// unavailable home directory); it and every component after it are
/// [`Tint::Invalid`]. Components before the final one passed as readable
/// directories, as did a leading `~`. The final component takes `last`, or
/// stays plain when `last` is `None` (a partial or new name). Separators are
/// never segments; the renderer colors every `/` itself.
pub(crate) fn paint(
    draft: &str,
    invalid: Option<&Range<usize>>,
    last: Option<Tint>,
) -> Vec<Segment> {
    let start = root_start(draft);
    let tainted = |range: &Range<usize>| invalid.is_some_and(|bad| range.end > bad.start);
    let mut segments = Vec::new();
    if start > 0 && draft.starts_with('~') {
        let home = 0..1;
        let tint = if tainted(&home) {
            Tint::Invalid
        } else {
            Tint::Directory
        };
        segments.push(Segment { range: home, tint });
    }
    let parts: Vec<_> = components(draft, start).collect();
    for (index, range) in parts.iter().enumerate() {
        let tint = if tainted(range) {
            Tint::Invalid
        } else if index + 1 == parts.len() {
            match last {
                Some(tint) => tint,
                None => continue,
            }
        } else {
            Tint::Directory
        };
        segments.push(Segment {
            range: range.clone(),
            tint,
        });
    }
    segments
}

/// The native directory that `draft[..end]` names, resolved like the draft:
/// against the root, the home directory, or the relative `base`. `None` when
/// the home directory is unavailable.
pub(super) fn resolve(place: &Place, base: &Path, draft: &str, end: usize) -> Option<PathBuf> {
    let root = Root::new(base, draft, || place.known_home()).ok()?;
    Some(if end <= root.start {
        root.directory
    } else {
        root.through(draft, end)
    })
}

fn invalid_with_parent(at: &At, parent: Option<PathBuf>, diagnostic: Diagnostic) -> Outcome {
    advisory(
        parent.and_then(|parent| list(at, &parent, &Browse::First, None).ok()),
        Some(diagnostic),
    )
}

fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}

/// Keep the display spelling when its lexical parent is also the native parent.
pub(super) fn native_parent(directory: &Path) -> io::Result<PathBuf> {
    let native = directory.join("..");
    let metadata = fs::metadata(&native)?;
    if let Some(lexical) = directory.parent()
        && fs::metadata(lexical).is_ok_and(|candidate| same_file(&metadata, &candidate))
    {
        Ok(lexical.to_owned())
    } else {
        fs::canonicalize(native)
    }
}

/// On a case-folding or normalizing filesystem, the input may resolve under another spelling.
pub(super) fn equivalent_entry(
    parent: &Path,
    path: &Path,
    name: &str,
    cancel: &Cancellation,
) -> io::Result<Entry> {
    let metadata = fs::symlink_metadata(path)?;
    let folded = name.to_lowercase();
    let mut candidate = None;
    for entry in fs::read_dir(parent)? {
        if cancel.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let entry = entry?;
        if entry
            .metadata()
            .is_ok_and(|other| same_file(&metadata, &other))
        {
            let native = entry.file_name();
            if native
                .to_str()
                .is_some_and(|text| text.to_lowercase() == folded)
            {
                return Ok(Entry {
                    file: true,
                    name: native,
                });
            }
            candidate.get_or_insert(native);
        }
    }
    candidate
        .map(|name| Entry { file: true, name })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Entry disappeared"))
}

/// Inspect a draft for preview, completion, or final submission.
pub(super) fn inspect(
    at: &At,
    base: &Path,
    draft: &str,
    mode: Mode,
    purpose: Inspect,
) -> io::Result<Outcome> {
    let home;
    let base = if base.as_os_str().is_empty() {
        home = at.home()?;
        &home
    } else {
        base
    };
    let root = match Root::new(base, draft, || at.home()) {
        Ok(root) => root,
        Err(error) => {
            return Ok(advisory(
                None,
                Some(invalid(draft, 0..1, &error.to_string())),
            ));
        }
    };
    if let Inspect::Complete(caret) = purpose {
        return complete(at, base, &root, draft, caret, mode);
    }
    let submit = matches!(purpose, Inspect::Submit);
    let Some(last) = components(draft, root.start).last() else {
        return match list(at, &root.through(draft, draft.len()), &Browse::First, None) {
            Ok(page) if submit => Ok(Outcome::Page { page, enter: true }),
            Ok(page) => Ok(named(Some(page), None, Some(Tint::Directory))),
            Err(error) => Ok(advisory(
                None,
                Some(invalid(draft, 0..root.start, &error.to_string())),
            )),
        };
    };
    let path = root.through(draft, last.end);
    let trailing_slash = draft.ends_with('/');
    let kind = at.kind(&path);
    // A file of a server opens even when the folders above it can not be listed.
    if at.is_remote()
        && submit
        && !trailing_slash
        && !mode.destination()
        && matches!(kind, Ok(Kind::File))
    {
        return Ok(Outcome::File(path));
    }
    let parent = match readable_prefix(at, &root, draft, last.start) {
        Ok(parent) => parent,
        Err((parent, diagnostic)) => return Ok(invalid_with_parent(at, parent, diagnostic)),
    };
    let failure = match kind {
        Ok(Kind::Folder) => {
            match list(at, &root.through(draft, draft.len()), &Browse::First, None) {
                Ok(page) if submit => return Ok(Outcome::Page { page, enter: true }),
                Ok(page) => return Ok(named(Some(page), None, Some(Tint::Directory))),
                Err(error) => error.to_string(),
            }
        }
        Ok(_) if trailing_slash => "Expected a directory".into(),
        Ok(_) if mode.destination() => EXISTS.into(),
        Ok(Kind::File) if submit => return Ok(Outcome::File(path)),
        Ok(Kind::File) => {
            let name = &draft[last.clone()];
            let anchor = Entry {
                file: true,
                name: name.into(),
            };
            let page = list(at, &parent, &Browse::At(anchor), None).or_else(|error| {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
                let native = at.spelling(&parent, &path, name)?;
                list(at, &parent, &Browse::At(native), None)
            });
            match page {
                Ok(page) => return Ok(named(Some(page), None, Some(Tint::File))),
                Err(error) => error.to_string(),
            }
        }
        Ok(Kind::Other) => NOT_A_FILE.into(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => match at.find(&path) {
            Ok(()) if mode.destination() => EXISTS.into(),
            Ok(()) => "Broken link or unsupported entry".into(),
            Err(error) if error.kind() != io::ErrorKind::NotFound => error.to_string(),
            Err(_) => {
                if mode.destination() && !trailing_slash && submit {
                    return Ok(Outcome::File(path));
                }
                if !trailing_slash && !submit {
                    let mut usable = false;
                    let prefix = Some(&draft[last.clone()]);
                    let page = scan(at, &parent, &Browse::First, prefix, |_, can_open| {
                        usable |= !usable && can_open();
                    })?;
                    let error = (!usable && !mode.destination())
                        .then(|| invalid(draft, last, "Entry does not exist"));
                    return Ok(advisory(Some(page), error));
                }
                if trailing_slash {
                    "Directory does not exist".into()
                } else {
                    "Entry does not exist".into()
                }
            }
        },
        Err(error) => error.to_string(),
    };
    Ok(invalid_with_parent(
        at,
        Some(parent),
        invalid(draft, last, &failure),
    ))
}

/// Complete just the component at the caret and retain the suffix after it.
fn complete(
    at: &At,
    base: &Path,
    root: &Root,
    draft: &str,
    caret: usize,
    mode: Mode,
) -> io::Result<Outcome> {
    if caret < root.start {
        // Nothing to complete before the root, but the reply still colors the
        // field, so check the draft as a preview would.
        return inspect(at, base, draft, mode, Inspect::Preview);
    }
    let start = draft[..caret]
        .rfind('/')
        .map_or(root.start, |at| at + 1)
        .max(root.start);
    let end = draft[caret..]
        .find('/')
        .map_or(draft.len(), |at| caret + at);
    let parent = match readable_prefix(at, root, draft, start) {
        Ok(parent) => parent,
        Err((parent, diagnostic)) => return Ok(invalid_with_parent(at, parent, diagnostic)),
    };
    let prefix = &draft[start..caret];
    let mut first = None;
    let mut shared = String::new();
    let mut multiple = false;
    let page = scan(
        at,
        &parent,
        &Browse::First,
        Some(prefix),
        |entry, can_open| {
            if !can_open() {
                return;
            }
            let name = entry
                .name
                .to_str()
                .expect("only UTF-8 names match a text prefix");
            if first.is_none() {
                shared.push_str(name);
                first = Some(entry.file);
            } else {
                multiple = true;
                let common = shared
                    .chars()
                    .zip(name.chars())
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a.len_utf8())
                    .sum();
                shared.truncate(common);
            }
        },
    )?;
    let mut completed = draft.to_owned();
    let completion = first.and_then(|file| {
        if multiple && shared == prefix {
            return None;
        }
        if !multiple && !file && end == draft.len() {
            shared.push('/');
        }
        completed.replace_range(start..end, &shared);
        Some((start..end, shared))
    });
    let Outcome::Draft {
        page: preview,
        diagnostic,
        last,
        ..
    } = inspect(at, base, &completed, mode, Inspect::Preview)?
    else {
        unreachable!("preview is advisory")
    };
    Ok(Outcome::Draft {
        page: if first.is_some() && !multiple {
            preview
        } else {
            Some(page)
        },
        completion,
        diagnostic,
        message: first.is_none().then_some("No matching names"),
        last,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    fn checked(base: &Path, draft: &str, mode: Mode, purpose: Inspect) -> Outcome {
        let cancel = Cancellation::default();
        inspect(&At::here(&cancel), base, draft, mode, purpose).unwrap()
    }

    fn segments(pairs: &[(Range<usize>, Tint)]) -> Vec<Segment> {
        pairs
            .iter()
            .map(|(range, tint)| Segment {
                range: range.clone(),
                tint: *tint,
            })
            .collect()
    }

    /// Directories before the final component are cyan, the final one takes
    /// the checked kind, and the first invalid component taints the rest.
    #[test]
    fn paints_components_by_what_they_name() {
        use Tint::{Directory, File, Invalid};
        assert_eq!(
            paint("/a/b/c.txt", None, Some(File)),
            segments(&[(1..2, Directory), (3..4, Directory), (5..10, File)])
        );
        assert_eq!(
            paint("a/bogus/x/", Some(&(2..7)), None),
            segments(&[(0..1, Directory), (2..7, Invalid), (8..9, Invalid)])
        );
        assert_eq!(
            paint("src//Carg", None, None),
            segments(&[(0..3, Directory)])
        );
        assert_eq!(
            paint("~/src/", None, Some(Directory)),
            segments(&[(0..1, Directory), (2..5, Directory)])
        );
        assert_eq!(
            paint("~/x", Some(&(0..1)), None),
            segments(&[(0..1, Invalid), (2..3, Invalid)])
        );
        assert_eq!(paint("~notes", None, Some(File)), segments(&[(0..6, File)]));
        assert!(paint("", None, Some(Directory)).is_empty());
        assert!(paint("/", None, Some(Directory)).is_empty());
    }

    /// The check names the final component's kind only when it is an exact,
    /// usable entry for the dialog's mode.
    #[test]
    fn inspection_names_the_final_component() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::create_dir(base.join("one")).unwrap();
        fs::write(base.join("one/report.txt"), "").unwrap();
        let last = |draft: &str, mode: Mode| match checked(base, draft, mode, Inspect::Preview) {
            Outcome::Draft {
                diagnostic, last, ..
            } => (diagnostic.map(|error| error.component), last),
            _ => panic!("preview is advisory"),
        };
        assert_eq!(last("one", Mode::Open), (None, Some(Tint::Directory)));
        assert_eq!(last("one/", Mode::Follow), (None, Some(Tint::Directory)));
        assert_eq!(last("one/report.txt", Mode::Open), (None, Some(Tint::File)));
        assert_eq!(last("one/rep", Mode::Open), (None, None));
        assert_eq!(last("one/zzz", Mode::Open), (Some(4..7), None));
        assert_eq!(last("one/new.txt", Mode::Save), (None, None));
        assert_eq!(last("one/report.txt", Mode::Save), (Some(4..14), None));
        assert_eq!(last("", Mode::Open), (None, Some(Tint::Directory)));
        assert!(matches!(
            checked(base, "one/rep", Mode::Open, Inspect::Complete(7)),
            Outcome::Draft {
                completion: Some(_),
                last: Some(Tint::File),
                ..
            }
        ));
        // Completing before the root still checks the draft, so an invalid
        // component is reported rather than passed as a directory.
        let draft = format!("{}/no_such_zz/x", base.display());
        let missing = draft.find("no_such_zz").unwrap();
        for caret in [0, 1] {
            assert!(matches!(
                checked(base, &draft, Mode::Open, Inspect::Complete(caret)),
                Outcome::Draft { completion: None, diagnostic: Some(error), .. }
                    if error.component.start == missing
            ));
        }
        // The same holds inside `~/`, whose root ends after byte 2.
        let name = "ede-no-such-component-zz";
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && !path.join(name).exists())
        {
            assert!(home.is_dir());
            let draft = format!("~/{name}/x");
            for caret in [0, 1] {
                assert!(matches!(
                    checked(base, &draft, Mode::Open, Inspect::Complete(caret)),
                    Outcome::Draft { completion: None, diagnostic: Some(error), .. }
                        if error.component == (2..2 + name.len())
                ));
            }
        }
    }

    /// A clicked component resolves like the draft itself: against the base,
    /// the root, or the home directory.
    #[test]
    fn resolves_a_draft_prefix_to_its_directory() {
        let base = Path::new("/base/dir");
        assert_eq!(
            resolve(&Place::Here, base, "one/two/x", 3),
            Some(base.join("one"))
        );
        assert_eq!(
            resolve(&Place::Here, base, "one/two/x", 7),
            Some(base.join("one/two"))
        );
        assert_eq!(
            resolve(&Place::Here, base, "/tmp/x", 4),
            Some(PathBuf::from("/tmp"))
        );
        assert_eq!(
            resolve(&Place::Here, base, "/tmp/x", 1),
            Some(PathBuf::from("/"))
        );
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            assert_eq!(
                resolve(&Place::Here, base, "~/src/x", 1),
                Some(home.clone())
            );
            assert_eq!(
                resolve(&Place::Here, base, "~/src/x", 5),
                Some(home.join("src"))
            );
        }
    }

    #[test]
    fn reports_first_invalid_component_and_retains_deepest_readable_listing() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::create_dir(base.join("one")).unwrap();
        fs::write(base.join("one/report with spaces"), "").unwrap();
        for (draft, component, reason) in [
            ("one/bogus/report", "bogus", "No such file"),
            (
                "one/report with spaces/",
                "report with spaces",
                "Expected a directory",
            ),
            (
                "one/report with spaces/next",
                "report with spaces",
                "Not a directory",
            ),
        ] {
            let Outcome::Draft {
                page: Some(page),
                diagnostic: Some(error),
                ..
            } = checked(base, draft, Mode::Open, Inspect::Preview)
            else {
                panic!("expected a diagnostic and a usable listing for {draft}");
            };
            assert_eq!(page.directory, base.join("one"));
            assert_eq!(&draft[error.component], component);
            assert!(error.message.contains(reason), "{}", error.message);
        }
        let blocked = base.join("one/blocked");
        fs::create_dir(&blocked).unwrap();
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&blocked).is_err() {
            let draft = "one/blocked/file";
            assert!(matches!(
                checked(base, draft, Mode::Open, Inspect::Preview),
                Outcome::Draft { page: Some(page), diagnostic: Some(error), .. }
                    if page.directory == base.join("one")
                        && &draft[error.component.clone()] == "blocked"
                        && error.message.contains("Permission denied")
            ));
        }
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700)).unwrap();

        let draft = format!("one/{}/file", "missing".repeat(8));
        assert!(matches!(
            checked(base, &draft, Mode::Open, Inspect::Preview),
            Outcome::Draft { diagnostic: Some(error), .. }
                if error.message.starts_with("No such file or directory")
                    && error.component.len() == 56
        ));
    }

    #[test]
    fn follows_native_dot_and_symlink_traversal() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::create_dir_all(base.join("deep/inside")).unwrap();
        fs::write(base.join("deep/report with spaces"), "").unwrap();
        symlink("deep/inside", base.join("link")).unwrap();
        assert_eq!(
            native_parent(&base.join("link/.."))
                .unwrap()
                .canonicalize()
                .unwrap(),
            base.canonicalize().unwrap()
        );
        let draft = "./link/../report with spaces";
        for mode in [Mode::Open, Mode::Follow] {
            let Outcome::File(path) = checked(base, draft, mode, Inspect::Submit) else {
                panic!("expected regular file after native .. traversal");
            };
            assert_eq!(path.as_os_str(), base.join(draft).as_os_str());
            assert_eq!(
                path.canonicalize().unwrap(),
                base.join("deep/report with spaces").canonicalize().unwrap()
            );
        }
        if let Some(home) = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            assert_eq!(
                Root::new(base, "~", || Place::Here.known_home())
                    .unwrap()
                    .through("~", 1),
                home
            );
            assert_eq!(
                Root::new(base, "~/a", || Place::Here.known_home())
                    .unwrap()
                    .through("~/a", 3),
                home.join("a")
            );
        }
    }

    #[test]
    fn completes_hidden_unicode_and_off_page_entries_without_rewriting_other_components() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        for index in 0..200 {
            fs::write(base.join(format!("entry-{index:03}")), "").unwrap();
        }
        fs::write(base.join(".藏-note"), "").unwrap();
        fs::write(base.join("z-archive-a"), "").unwrap();
        fs::write(base.join("z-archive-b"), "").unwrap();
        fs::create_dir_all(base.join("folder/subfolder")).unwrap();
        fs::write(base.join("folder/subfolder/report"), "").unwrap();

        for (draft, caret, replacement) in [
            (".藏", ".藏".len(), ".藏-note"),
            ("z-ar", "z-ar".len(), "z-archive-"),
            ("folder/sub-old/report", "folder/sub".len(), "subfolder"),
        ] {
            let Outcome::Draft {
                completion: Some((range, text)),
                diagnostic: None,
                ..
            } = checked(base, draft, Mode::Open, Inspect::Complete(caret))
            else {
                panic!("expected an advisory completion for {draft}");
            };
            assert_eq!(text, replacement);
            if draft.contains('/') {
                let mut completed = draft.to_owned();
                completed.replace_range(range, &text);
                assert_eq!(completed, "folder/subfolder/report");
            }
        }
        let shared = "z-archive-";
        assert!(matches!(
            checked(base, shared, Mode::Open, Inspect::Complete(shared.len())),
            Outcome::Draft { page: Some(page), completion: None, .. } if page.entries.len() == 2
        ));
        assert!(matches!(
            checked(base, "no-such-prefix", Mode::Open, Inspect::Complete(14)),
            Outcome::Draft {
                message: Some("No matching names"),
                completion: None,
                ..
            }
        ));
        assert!(matches!(
            checked(base, "entry-198", Mode::Open, Inspect::Preview),
            Outcome::Draft { page: Some(page), diagnostic: None, .. }
                if page.previous && page.entries[0].name == "entry-198"
        ));
    }

    #[test]
    fn exact_preview_uses_filesystem_spelling_but_completion_uses_literal_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::write(base.join("Report.txt"), "").unwrap();
        if base.join("report.txt").exists() {
            assert!(matches!(
                checked(base, "report.txt", Mode::Open, Inspect::Preview),
                Outcome::Draft { page: Some(page), diagnostic: None, .. }
                    if page.entries[0].name == "Report.txt"
            ));
        }
        assert!(matches!(
            checked(base, "rep", Mode::Open, Inspect::Complete(3)),
            Outcome::Draft {
                message: Some("No matching names"),
                ..
            }
        ));
    }

    #[test]
    fn invalid_suffix_and_unusable_matches_still_report_diagnostics() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        symlink("missing", base.join("broken")).unwrap();
        fs::create_dir(base.join("folder")).unwrap();
        fs::create_dir(base.join("folder-alternate")).unwrap();
        for purpose in [Inspect::Preview, Inspect::Complete(2)] {
            assert!(matches!(
                checked(base, "br", Mode::Open, purpose),
                Outcome::Draft { completion: None, diagnostic: Some(error), .. }
                    if error.component == (0..2)
            ));
        }
        let draft = "folder/missing/file";
        assert!(matches!(
            checked(base, draft, Mode::Open, Inspect::Complete(6)),
            Outcome::Draft { diagnostic: Some(error), completion: None, .. }
                if &draft[error.component.clone()] == "missing"
        ));
    }

    #[test]
    fn destination_validation_rejects_occupied_entries_and_rechecks_after_preview() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        for mode in [Mode::Save, Mode::Export] {
            let draft = mode.label();
            assert!(matches!(
                checked(base, draft, mode, Inspect::Preview),
                Outcome::Draft {
                    diagnostic: None,
                    ..
                }
            ));
            assert!(matches!(
                checked(base, draft, mode, Inspect::Submit),
                Outcome::File(path) if path == base.join(draft)
            ));
            fs::write(base.join(draft), "other contents").unwrap();
            assert!(matches!(
                checked(base, draft, mode, Inspect::Submit),
                Outcome::Draft { diagnostic: Some(error), .. }
                    if error.message.contains("Destination exists")
            ));
            assert_eq!(
                fs::read_to_string(base.join(draft)).unwrap(),
                "other contents"
            );
            for invalid in ["missing/subfile", "not-a-directory/"] {
                assert!(matches!(
                    checked(base, invalid, mode, Inspect::Submit),
                    Outcome::Draft {
                        diagnostic: Some(_),
                        ..
                    }
                ));
            }
        }
        symlink("missing-target", base.join("broken")).unwrap();
        assert!(matches!(
            checked(base, "broken", Mode::Export, Inspect::Submit),
            Outcome::Draft { diagnostic: Some(error), .. }
                if error.message.contains("Destination exists")
        ));
    }
    /// A named pipe is neither a regular file nor a directory, and a
    /// dangling symlink names nothing to open; both are refused with their
    /// reason, while Save As treats either name as taken.
    #[test]
    fn fifo_and_dangling_link_are_refused() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        nix::unistd::mkfifo(&base.join("pipe"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        symlink("missing-target", base.join("dangling")).unwrap();
        let refused = |draft: &str, mode: Mode| match checked(base, draft, mode, Inspect::Submit) {
            Outcome::Draft {
                diagnostic: Some(error),
                ..
            } => {
                assert_eq!(&draft[error.component.clone()], draft.trim_end_matches('/'));
                error.message
            }
            other => panic!("{draft}: expected a refusal, got {other:?}"),
        };
        for mode in [Mode::Open, Mode::Follow] {
            assert_eq!(
                refused("pipe", mode),
                "pipe: Choose a regular file or a directory"
            );
            assert_eq!(
                refused("dangling", mode),
                "dangling: Broken link or unsupported entry"
            );
        }
        assert_eq!(refused("pipe/", Mode::Open), "pipe: Expected a directory");
        for name in ["pipe", "dangling"] {
            assert!(refused(name, Mode::Save).contains("Destination exists"));
        }
    }

    /// Up keeps the typed spelling of a plain parent, and leaves a symlinked
    /// directory for its real parent, as `cd ..` in a shell does not.
    #[test]
    fn parent_keeps_lexical_spelling_and_resolves_symlinked_dirs() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::create_dir_all(base.join("plain/child")).unwrap();
        fs::create_dir_all(base.join("deep/inside")).unwrap();
        symlink("deep/inside", base.join("link")).unwrap();
        assert_eq!(
            native_parent(&base.join("plain/child"))
                .unwrap()
                .as_os_str(),
            base.join("plain").as_os_str(),
            "the lexical spelling is kept"
        );
        symlink("plain", base.join("alias")).unwrap();
        assert_eq!(
            native_parent(&base.join("alias/child"))
                .unwrap()
                .as_os_str(),
            base.join("alias").as_os_str(),
            "a symlinked spelling of the same parent is kept, not resolved"
        );
        assert_eq!(
            native_parent(&base.join("link")).unwrap(),
            base.join("deep").canonicalize().unwrap(),
            "a symlinked directory's parent is where it really lives"
        );
        assert!(native_parent(&base.join("gone")).is_err());
    }
    /// On a case-insensitive filesystem a draft spelled in another case
    /// previews the entry under its native spelling instead of failing.
    #[cfg(target_os = "macos")]
    #[test]
    fn case_folded_draft_previews_the_native_entry() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path();
        fs::write(base.join("Readme.TXT"), "").unwrap();
        if fs::metadata(base.join("readme.txt")).is_err() {
            return; // A case-sensitive volume has nothing to fold.
        }
        let Outcome::Draft {
            page: Some(page),
            diagnostic: None,
            last: Some(Tint::File),
            ..
        } = checked(base, "readme.txt", Mode::Open, Inspect::Preview)
        else {
            panic!("expected a preview of the native entry");
        };
        assert!(
            page.entries
                .iter()
                .any(|entry| entry.name == std::ffi::OsStr::new("Readme.TXT")),
            "{:?}",
            page.entries
        );
    }
}
