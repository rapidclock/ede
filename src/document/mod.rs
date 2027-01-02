//! Disk-backed UTF-8 documents, independent of terminal state.
//!
//! [`Document`] and [`Snapshot`] perform blocking storage work and belong on a
//! storage worker, never the terminal thread. [`StorageService`] is the bounded,
//! nonblocking bridge. Logical offsets exclude a leading UTF-8 BOM.

mod bitmap;
mod cache;
mod cleanup;
mod closed;
mod compact;
mod folder;
mod history;
mod index;
mod kept;
mod left;
mod live;
mod model;
mod platform;
mod prepared_edit;
mod refresh;
mod resources;
mod save;
mod server;
mod service;
mod sleep;
mod snapshot;
mod source;
mod transaction;
mod tree;
mod types;

pub use closed::{ClosedText, KeptText};
pub(crate) use folder::Folder;
pub use kept::{Found, KeptEdits, Noted, OpenKept, Restored, Warning};
pub(crate) use kept::{KeptTexts, StoredText, There};
pub use left::{Backup, Unsaved};
pub(crate) use left::{LeftText, LeftTexts, OpenLeft};
#[doc(hidden)]
pub use live::CaptureAdoption;
pub(crate) use live::{Capture, CaptureFactory, StoredCopy};
pub use model::Document;
pub(crate) use platform::{
    Unsynced, Version as FileVersion, headroom, is_short_of_files, open_regular,
};
pub use prepared_edit::{EditReport, EditTask, PreparedEdit};
pub use refresh::{FileObservation, PreparedRefresh, RefreshProgress, RefreshReport, RefreshTask};
pub(crate) use refresh::{observe, observe_on, open_observed};
pub(crate) use resources::Permit;
pub(crate) use save::{Earlier, UNANSWERED, UntilBackup};
pub use save::{SaveOutcome, SaveReport, SaveTarget};
pub use server::Fetched;
pub(crate) use server::fetch;
pub use service::{
    Completion, DocumentInfo, Job, Request, Response, Shutdown, StorageService, SubmissionError,
};
#[cfg(test)]
pub(crate) use sleep::RECORD_BYTES;
pub use snapshot::{Snapshot, Window};
pub use transaction::StagedTransaction;
pub(crate) use types::NEWER_EDITS_LOST;
pub use types::{
    ByteOffset, Cancellation, DocumentId, Edit, Error, FaultInjector, Format, IoPoint, JobId,
    Newline, OpenOptions, OpenProgress, Revision, SourceId, StorageLimits, StorageStats, TextRange,
};
