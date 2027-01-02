//! The text of a tab that is not loaded, read from where it lies.
//!
//! A search does not load the tabs that nobody has needed yet: it reads their
//! files, and the stored texts of scratches, by itself. What it finds is good
//! for the tab as long as that is the text the tab gets when it is loaded, and
//! [`Unread`] is what tells.
//!
//! The same goes for a tab that sleeps when another program has changed its file
//! ([`Followed`]), or another window its scratch: the text that it sleeps with is not
//! the one that it has as soon as it is shown.

use super::{
    folder::{self, Left},
    *,
};
use crate::document::FileObservation;

/// Where the text of a tab is that is not loaded.
#[derive(Clone, Debug)]
pub(in crate::editor) enum Source {
    File(PathBuf),
    /// The stored text of a scratch or a web page. A newer one gets another
    /// name, so what is under this name is never another text. `content` is
    /// the number that the catalog has for it, if it has one.
    Stored {
        path: PathBuf,
        content: Option<u64>,
    },
}

/// Why a tab was not searched where its text lies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refusal {
    /// The tab would not open either, or its file cannot be read.
    Left(Left),
    /// The tab has to be loaded to be searched.
    Load,
}

/// The file of a tab that sleeps, as it was when the tab took its text from it.
#[derive(Debug)]
pub(in crate::editor) struct Followed {
    pub(in crate::editor) path: PathBuf,
    pub(in crate::editor) known: FileObservation,
}

impl Followed {
    /// The text that another program has written to the file since, of `limit` bytes at
    /// most. There is none when the file is gone or has no text that ede can open: then
    /// the tab keeps what it has.
    pub(super) fn newer(self, limit: u64) -> Result<Option<(Unread, String)>, Refusal> {
        if !document::observe(&self.path).is_ok_and(|seen| seen != self.known) {
            return Ok(None);
        }
        match Unread::read(Source::File(self.path), limit) {
            Ok(newer) => Ok(Some(newer)),
            Err(Refusal::Left(_)) => Ok(None),
            Err(Refusal::Load) => Err(Refusal::Load),
        }
    }
}

/// A text that was read without loading its tab.
#[derive(Debug)]
pub(super) struct Unread {
    source: Source,
    /// The file as it was before and after it was read, or `None` when
    /// somebody wrote to it in between.
    seen: Option<FileObservation>,
}

impl Unread {
    /// Read the text at `source`, of `limit` bytes at most.
    pub(super) fn read(source: Source, limit: u64) -> Result<(Self, String), Refusal> {
        let (file, seen) = match &source {
            Source::File(path) => match document::open_observed(path) {
                Ok((file, seen)) => (file, Some(seen)),
                Err(Error::UnsupportedType) => return Err(Refusal::Left(Left::Special)),
                Err(_) => return Err(Refusal::Left(Left::Unreadable)),
            },
            // Another window may just have stored a newer text.
            Source::Stored { path, .. } => (
                crate::recovery::open_object(path).map_err(|_| Refusal::Load)?,
                None,
            ),
        };
        let text = folder::read_text(&file, limit).map_err(|left| match left {
            Left::Large => Refusal::Load,
            left => Refusal::Left(left),
        })?;
        let seen = seen.filter(|seen| seen.is_still(&file));
        Ok((Self { source, seen }, text))
    }

    /// Read the same text again, or nothing when it is not the same any more.
    pub(super) fn again(&self) -> Option<String> {
        let (now, text) = Self::read(self.source.clone(), folder::Limits::default().size).ok()?;
        let same = match &self.source {
            Source::File(_) => self.seen.is_some() && self.seen == now.seen,
            Source::Stored { .. } => true,
        };
        same.then_some(text)
    }

    /// Whether a tab has this text that was loaded from the file `seen`, or
    /// from the stored text number `stored`.
    pub(super) fn is_loaded_from(
        &self,
        seen: Option<&FileObservation>,
        stored: Option<u64>,
    ) -> bool {
        match &self.source {
            Source::File(_) => self.seen.is_some() && self.seen.as_ref() == seen,
            Source::Stored { content, .. } => *content == stored,
        }
    }
}
