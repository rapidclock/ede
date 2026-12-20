//! Language registration and syntax metadata shared by the editor and analysis worker.

mod config;
mod engine;
mod limits;
mod projection;
mod wire;
mod worker;

pub(crate) use config::{Config, Foreground, Palette};
pub(crate) use projection::{Projection, Styled, ViewKey};
pub use wire::serve;
pub(crate) use worker::{
    ProcessControl, Session, WORK_CHARGE, Work, WorkerResult, read_config, validate_config,
};

use std::{path::Path, sync::LazyLock};

/// Native suffixes, stable configuration identifiers, and display names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Language {
    pub(crate) id: &'static str,
    pub(crate) label: &'static str,
    extensions: &'static [&'static str],
}

impl Language {
    /// Build one registration. Built-in suffixes also serve as fence aliases.
    const fn new(
        id: &'static str,
        label: &'static str,
        extensions: &'static [&'static str],
    ) -> Self {
        Self {
            id,
            label,
            extensions,
        }
    }

    /// Native extension lookup preserves non-UTF-8 path stems.
    fn extension(extension: &[u8]) -> Option<&'static Self> {
        LANGUAGES.iter().find(|entry| {
            entry
                .extensions
                .iter()
                .any(|suffix| extension.eq_ignore_ascii_case(suffix.as_bytes()))
        })
    }

    /// Explicit identifiers in config are canonical lower-case names.
    fn by_id(id: &str) -> Option<&'static Self> {
        LANGUAGES.iter().find(|entry| entry.id == id)
    }
}

/// Registrations are shared by detection, the picker and worker protocol.
const LANGUAGES: &[Language] = &[
    Language::new("markdown", "Markdown", &["md", "markdown"]),
    Language::new("toml", "TOML", &["toml"]),
    Language::new("yaml", "YAML", &["yaml", "yml"]),
    Language::new("json", "JSON", &["json"]),
    Language::new("javascript", "JavaScript", &["js", "mjs", "cjs"]),
    Language::new("typescript", "TypeScript", &["ts", "mts", "cts"]),
    Language::new("python", "Python", &["py", "pyi"]),
    Language::new("rust", "Rust", &["rs"]),
    Language::new("ini", "INI", &["ini"]),
    Language::new("xml", "XML", &["xml"]),
    Language::new("html", "HTML", &["html", "htm"]),
    Language::new("css", "CSS", &["css"]),
    Language::new("rst", "reStructuredText", &["rst", "rest"]),
    Language::new("csv", "CSV", &["csv"]),
    Language::new("tsv", "TSV", &["tsv"]),
    Language::new("c", "C", &["c", "h"]),
    Language::new(
        "cpp",
        "C++",
        &["cpp", "cc", "cxx", "c++", "hpp", "hh", "hxx", "h++"],
    ),
    Language::new("java", "Java", &["java"]),
    Language::new("go", "Go", &["go"]),
];

/// Auto follows the committed filename. Manual choices last until the tab closes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Choice {
    #[default]
    Auto,
    Plain,
    Syntax(&'static Language),
}

impl Choice {
    /// Iterate over the picker options in display order: Auto, Plain Text, then
    /// every language sorted by its label, ignoring ASCII case.
    ///
    /// Picker rows are positions in this order. Worker protocol codes use the
    /// registration order in `LANGUAGES` instead, so sorting here changes no
    /// wire code.
    pub(crate) fn options() -> impl Iterator<Item = Self> {
        static SORTED: LazyLock<Vec<&'static Language>> = LazyLock::new(|| {
            let mut sorted: Vec<_> = LANGUAGES.iter().collect();
            sorted.sort_by_key(|language| language.label.to_ascii_lowercase());
            sorted
        });
        [Self::Auto, Self::Plain]
            .into_iter()
            .chain(SORTED.iter().copied().map(Self::Syntax))
    }

    /// Resolve the actual parser from this choice and the active associations.
    pub(crate) fn effective(
        self,
        path: Option<&Path>,
        config: &Config,
    ) -> Option<&'static Language> {
        match self {
            Self::Auto => path.and_then(|path| config.detect(path)),
            Self::Plain => None,
            Self::Syntax(language) => Some(language),
        }
    }

    /// The name used for Auto detection of a tab.
    ///
    /// Local tabs use their path. A remote tab uses its URL's last path
    /// segment when `config` recognizes it, and otherwise a name derived from
    /// the response Content-Type, so `/api/data?x=1` served as JSON still
    /// highlights as JSON.
    pub(crate) fn detection_path<'a>(
        path: Option<&'a Path>,
        remote: Option<&'a crate::remote::Status>,
        config: &Config,
    ) -> Option<&'a Path> {
        let Some(remote) = remote else {
            return path;
        };
        remote
            .name_hint()
            .filter(|name| config.detect(name).is_some())
            .or_else(|| remote.type_hint())
            .or_else(|| remote.name_hint())
    }

    /// Effective language label for the picker and Tab Details.
    pub(crate) fn name(self, path: Option<&Path>, config: &Config) -> &'static str {
        self.effective(path, config)
            .map_or("Plain Text", |language| language.label)
    }
}

/// Semantic foreground categories accepted in themes and custom queries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum Category {
    Comment,
    String,
    Number,
    Keyword,
    Type,
    Property,
    Markup,
    Function,
    Constant,
    Operator,
    Punctuation,
    Variable,
    Tag,
    Attribute,
    Code,
    Heading1,
    Heading2,
    Heading3,
    Heading4,
    Heading5,
    Heading6,
    ListMarker,
    OrderedListMarker,
    QuoteMarker,
    CodeDelimiter,
    FenceLanguage,
    Emphasis,
    StrongEmphasis,
    Strikethrough,
    Link,
    LinkTarget,
    TaskChecked,
    TaskUnchecked,
    TableHeader,
    Separator,
}

impl Category {
    /// Canonical theme names and wire order.
    const ALL: &[(Self, &str)] = &[
        (Self::Comment, "comment"),
        (Self::String, "string"),
        (Self::Number, "number"),
        (Self::Keyword, "keyword"),
        (Self::Type, "type"),
        (Self::Property, "property"),
        (Self::Markup, "markup"),
        (Self::Function, "function"),
        (Self::Constant, "constant"),
        (Self::Operator, "operator"),
        (Self::Punctuation, "punctuation"),
        (Self::Variable, "variable"),
        (Self::Tag, "tag"),
        (Self::Attribute, "attribute"),
        (Self::Code, "code"),
        (Self::Heading1, "heading_1"),
        (Self::Heading2, "heading_2"),
        (Self::Heading3, "heading_3"),
        (Self::Heading4, "heading_4"),
        (Self::Heading5, "heading_5"),
        (Self::Heading6, "heading_6"),
        (Self::ListMarker, "list_marker"),
        (Self::OrderedListMarker, "ordered_list_marker"),
        (Self::QuoteMarker, "quote_marker"),
        (Self::CodeDelimiter, "code_delimiter"),
        (Self::FenceLanguage, "fence_language"),
        (Self::Emphasis, "emphasis"),
        (Self::StrongEmphasis, "strong_emphasis"),
        (Self::Strikethrough, "strikethrough"),
        (Self::Link, "link"),
        (Self::LinkTarget, "link_target"),
        (Self::TaskChecked, "task_checked"),
        (Self::TaskUnchecked, "task_unchecked"),
        (Self::TableHeader, "table_header"),
        (Self::Separator, "separator"),
    ];

    /// Inherit explicitly overridden colors from earlier, broader theme categories.
    fn theme_parent(self) -> Option<Self> {
        use Category::*;
        Some(match self {
            Heading1 | Heading2 | Heading3 | Heading4 | Heading5 | Heading6 | Emphasis
            | StrongEmphasis | Strikethrough | Link | LinkTarget | TaskChecked | TaskUnchecked
            | TableHeader => Markup,
            ListMarker | QuoteMarker | CodeDelimiter | Separator => Punctuation,
            OrderedListMarker => ListMarker,
            FenceLanguage => Code,
            _ => return None,
        })
    }

    /// Read a canonical name from user configuration.
    fn named(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .find(|(_, category)| *category == name)
            .map(|(category, _)| *category)
    }

    /// Decode a checked helper reply.
    fn from_byte(byte: u8) -> Option<Self> {
        Self::ALL
            .get(usize::from(byte))
            .map(|(category, _)| *category)
    }
}

/// Short reasons retained independently of transient editor status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Fallback {
    Size,
    Line,
    Timeout,
    Read,
    Worker,
    Startup,
    Transfer,
    Memory,
    Output,
    Cancelled,
    Busy,
}

impl Fallback {
    /// Only size and line fallback are reconsidered on ordinary edits.
    pub(crate) fn revision_specific(self) -> bool {
        matches!(self, Self::Size | Self::Line)
    }

    /// Text displayed alongside search, save and refresh state.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Size => "document exceeds 20 MiB",
            Self::Line => "a line exceeds 64 KiB",
            Self::Timeout => "analysis exceeded 250 ms",
            Self::Read => "snapshot read failed",
            Self::Worker => "analysis worker failed",
            Self::Startup => "analysis worker startup timed out",
            Self::Transfer => "analysis input transfer timed out",
            Self::Memory => "analysis memory limit reached",
            Self::Output => "invalid or over-budget analysis output",
            Self::Cancelled => "analysis cancelled",
            Self::Busy => "waiting for shared storage capacity",
        }
    }
}

/// Syntax preparation status for the active tab.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Status {
    #[default]
    Plain,
    Preparing,
    Ready,
    Fallback(Fallback),
}

impl Status {
    /// Describe the active analysis without replacing other editor notices.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::Plain => "Plain Text",
            Self::Preparing => "preparing",
            Self::Ready => "highlighted",
            Self::Fallback(reason) => reason.message(),
        }
    }
}

#[cfg(test)]
/// Project a synthetic stream's immutable snapshot using the real preflight and engine.
pub(crate) fn project_snapshot_for_test(
    snapshot: &crate::document::Snapshot,
    view: &crate::text::View,
    language: &'static Language,
) -> Vec<Styled> {
    let mut source = Vec::new();
    limits::transfer(
        snapshot,
        &crate::document::Cancellation::default(),
        crate::settings::SyntaxLimits::default(),
        &mut source,
    )
    .unwrap();
    // The test budget, not the interactive 250 ms analysis deadline: a
    // loaded test machine must not turn a slow parse into a failure.
    let deadline = crate::test_support::deadline();
    let analysis = engine::Analysis::new(
        String::from_utf8(source).unwrap(),
        language,
        &config::Rules::default(),
        deadline,
    )
    .unwrap();
    analysis
        .project(&projection::GlyphRun::collect(view).unwrap(), deadline)
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::Choice;

    /// The picker lists Auto and Plain Text first, then languages by label, ignoring case.
    #[test]
    fn picker_lists_languages_alphabetically() {
        let names: Vec<_> = Choice::options()
            .map(|choice| match choice {
                Choice::Auto => "Auto",
                Choice::Plain => "Plain Text",
                Choice::Syntax(language) => language.label,
            })
            .collect();
        assert_eq!(
            names,
            [
                "Auto",
                "Plain Text",
                "C",
                "C++",
                "CSS",
                "CSV",
                "Go",
                "HTML",
                "INI",
                "Java",
                "JavaScript",
                "JSON",
                "Markdown",
                "Python",
                "reStructuredText",
                "Rust",
                "TOML",
                "TSV",
                "TypeScript",
                "XML",
                "YAML",
            ]
        );
    }
}
