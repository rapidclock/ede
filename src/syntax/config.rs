//! Syntax palettes and atomically loaded file, fence and query customizations.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};
use toml::{Table, Value};

use super::{Category, LANGUAGES, Language};

pub(super) const SOURCE_LIMIT: usize = 256 * 1024;

/// Values map onto the terminal's ANSI palette or explicit truecolor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Foreground {
    Ansi(u8),
    Rgb(u8, u8, u8),
}

/// Foregrounds indexed by stable semantic category.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Palette([Foreground; Category::ALL.len()]);

impl Default for Palette {
    fn default() -> Self {
        Self::built_in(false)
    }
}

impl Palette {
    /// Built-in colors with equivalent contrast intent on dark and light terminals.
    fn built_in(light: bool) -> Self {
        use Category::*;
        let colors: [(Category, u8, u8); Category::ALL.len()] = [
            // Category, Dark palette, Light palette.
            (Comment, 8, 8),
            (String, 10, 2),
            (Number, 13, 5),
            (Keyword, 14, 4),
            (Type, 11, 6),
            (Property, 12, 4),
            (Markup, 13, 5),
            (Function, 12, 4),
            (Constant, 13, 5),
            (Operator, 15, 0),
            (Punctuation, 7, 8),
            (Variable, 12, 4),
            (Tag, 14, 5),
            (Attribute, 11, 6),
            (Code, 10, 2),
            (Heading1, 13, 5),
            (Heading2, 14, 6),
            (Heading3, 12, 4),
            (Heading4, 10, 2),
            (Heading5, 11, 1),
            (Heading6, 9, 8),
            (ListMarker, 11, 4),
            (OrderedListMarker, 14, 6),
            (QuoteMarker, 12, 4),
            (CodeDelimiter, 12, 4),
            (FenceLanguage, 11, 5),
            (Emphasis, 13, 5),
            (StrongEmphasis, 11, 1),
            (Strikethrough, 8, 8),
            (Link, 14, 4),
            (LinkTarget, 12, 6),
            (TaskChecked, 10, 2),
            (TaskUnchecked, 11, 5),
            (TableHeader, 13, 5),
            (Separator, 8, 8),
        ];
        let mut palette = [Foreground::Ansi(0); Category::ALL.len()];
        for (category, dark_color, light_color) in colors {
            palette[category as usize] =
                Foreground::Ansi(if light { light_color } else { dark_color });
        }
        Self(palette)
    }

    /// Resolve a category without allocating or reading configuration.
    pub(crate) fn color(&self, category: Category) -> Foreground {
        self.0[category as usize]
    }
}

/// Sources whose revision changes semantic analysis, independently of palette changes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Rules {
    pub(super) fences: BTreeMap<String, Option<&'static Language>>,
    pub(super) queries: BTreeMap<&'static str, String>,
}

impl Rules {
    /// Automatic fence aliases are ASCII case-insensitive. Plain aliases are reserved.
    pub(super) fn fence(&self, word: &str) -> Option<&'static Language> {
        if word.eq_ignore_ascii_case("text") || word.eq_ignore_ascii_case("plain") {
            return None;
        }
        let folded = word.to_ascii_lowercase();
        self.fences.get(&folded).copied().unwrap_or_else(|| {
            Language::by_id(&folded).or_else(|| Language::extension(folded.as_bytes()))
        })
    }
}

/// An immutable validated revision. An absent revision is equivalent to defaults.
#[derive(Debug, Default)]
pub(crate) struct Config {
    names: BTreeMap<String, Option<&'static Language>>,
    extensions: BTreeMap<String, Option<&'static Language>>,
    themes: BTreeMap<String, Palette>,
    pub(crate) default_theme: Option<String>,
    pub(super) rules: Arc<Rules>,
}

impl Config {
    /// Resolve exact basename, custom final extension, then bundled final extension.
    pub(super) fn detect(&self, path: &Path) -> Option<&'static Language> {
        if let Some(target) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| self.names.get(name))
        {
            return *target;
        }
        let extension = path.extension()?;
        if !self.extensions.is_empty()
            && let Some(extension) = extension.to_str()
            && let Some(target) = self.extensions.get(&extension.to_ascii_lowercase())
        {
            return *target;
        }
        Language::extension(extension.as_encoded_bytes())
    }

    /// Display built-in themes and valid configuration names in deterministic order.
    pub(crate) fn themes(&self) -> impl Iterator<Item = &str> {
        ["Dark", "Light"]
            .into_iter()
            .chain(self.themes.keys().map(String::as_str))
    }

    /// Theme lookup for initial selection, reload and explicit session choice.
    pub(crate) fn palette(&self, name: &str) -> Option<Palette> {
        match name {
            "Dark" => Some(Palette::built_in(false)),
            "Light" => Some(Palette::built_in(true)),
            _ => self.themes.get(name).copied(),
        }
    }

    /// Test whether analysis results can survive the configuration update.
    pub(crate) fn same_rules(&self, other: &Self) -> bool {
        self.rules == other.rules
    }

    /// Read all candidate sources under one byte cap. Missing paths use defaults.
    pub(super) fn load(root: &Path) -> io::Result<Self> {
        let mut remaining = SOURCE_LIMIT;
        let path = root.join("highlighting.toml");
        let mut config = match read(&path, &mut remaining)? {
            Some(text) => Self::parse(&text).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {error}", path.display()),
                )
            })?,
            None => Self::default(),
        };
        for id in LANGUAGES
            .iter()
            .map(|language| language.id)
            .chain([super::engine::INLINE])
        {
            let path = root.join(query_path(id));
            if let Some(text) = read(&path, &mut remaining)? {
                Arc::make_mut(&mut config.rules).queries.insert(id, text);
            }
        }
        Ok(config)
    }

    /// Parse a strict TOML schema and apply inheritance before publication.
    fn parse(text: &str) -> Result<Self, String> {
        let mut root = text.parse::<Table>().map_err(|error| {
            let line = error.span().map_or(1, |span| {
                memchr::memchr_iter(b'\n', &text.as_bytes()[..span.start.min(text.len())]).count()
                    + 1
            });
            format!("line {line}: {}", error.message())
        })?;
        let mut files = take_table(&mut root, "files")?;
        let names = associations(take_table(&mut files, "names")?, false, false)?;
        let extensions = associations(take_table(&mut files, "extensions")?, true, false)?;
        empty(&files, "files")?;
        let mut fences = take_table(&mut root, "fences")?;
        let aliases = associations(take_table(&mut fences, "aliases")?, true, true)?;
        empty(&fences, "fences")?;
        let mut themes = BTreeMap::new();
        for (name, value) in take_table(&mut root, "themes")? {
            if name.is_empty()
                || name.len() > 80
                || name.chars().any(char::is_control)
                || name.eq_ignore_ascii_case("dark")
                || name.eq_ignore_ascii_case("light")
            {
                return Err(format!("invalid or reserved theme name {name:?}"));
            }
            let Value::Table(mut theme) = value else {
                return Err(format!("{name}: expected table"));
            };
            let mut palette = match theme.remove("base").as_ref().and_then(Value::as_str) {
                Some("dark") => Palette::built_in(false),
                Some("light") => Palette::built_in(true),
                _ => return Err(format!("{name}: base must be dark or light")),
            };
            let mut overrides = [None; Category::ALL.len()];
            for (key, value) in take_table(&mut theme, "colors")? {
                let category = Category::named(&key)
                    .ok_or_else(|| format!("{name}: unknown category {key:?}"))?;
                let color = value.as_str().and_then(color).ok_or_else(|| {
                    format!("{name}.{key}: expected an ANSI color name or #RRGGBB")
                })?;
                overrides[category as usize] = Some(color);
            }
            for &(category, _) in Category::ALL {
                if let Some(color) =
                    std::iter::successors(Some(category), |entry| entry.theme_parent())
                        .find_map(|entry| overrides[entry as usize])
                {
                    palette.0[category as usize] = color;
                }
            }
            empty(&theme, &name)?;
            themes.insert(name, palette);
        }
        let default_theme = match root.remove("default_theme") {
            Some(Value::String(name))
                if name == "Dark" || name == "Light" || themes.contains_key(&name) =>
            {
                Some(name)
            }
            Some(_) => return Err("default_theme must name Dark, Light or a defined theme".into()),
            None => None,
        };
        empty(&root, "highlighting")?;
        Ok(Self {
            names,
            extensions,
            themes,
            default_theme,
            rules: Arc::new(Rules {
                fences: aliases,
                queries: BTreeMap::new(),
            }),
        })
    }
}

/// Load only regular bounded files so a FIFO or device cannot block reload indefinitely.
fn read(path: &Path, remaining: &mut usize) -> io::Result<Option<String>> {
    use std::os::unix::fs::OpenOptionsExt;
    let result = (|| {
        let mut file = match File::options()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular file",
            ));
        }
        let mut bytes = String::new();
        (&mut file)
            .take(*remaining as u64 + 1)
            .read_to_string(&mut bytes)?;
        *remaining = remaining.checked_sub(bytes.len()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "combined syntax configuration exceeds 256 KiB",
            )
        })?;
        Ok(Some(bytes))
    })();
    result.map_err(|error: io::Error| {
        io::Error::new(error.kind(), format!("{}: {error}", path.display()))
    })
}

/// Load and report the same path for the block and inline Markdown grammars.
pub(super) fn query_path(id: &str) -> PathBuf {
    if id == super::engine::INLINE {
        PathBuf::from("queries/markdown/inline-highlights.scm")
    } else {
        Path::new("queries").join(id).join("highlights.scm")
    }
}

/// Pull a named optional table out of a strict schema.
fn take_table(parent: &mut Table, key: &str) -> Result<Table, String> {
    match parent.remove(key) {
        None => Ok(Table::new()),
        Some(Value::Table(table)) => Ok(table),
        _ => Err(format!("{key}: expected a table")),
    }
}

/// Reject misspelled or unsupported keys early.
fn empty(table: &Table, parent: &str) -> Result<(), String> {
    if let Some((key, _)) = table.iter().next() {
        return Err(format!("{parent}: unknown key {key:?}"));
    }
    Ok(())
}

/// Normalize ASCII-folded maps while checking duplicates and reserved aliases.
fn associations(
    source: Table,
    fold: bool,
    fence: bool,
) -> Result<BTreeMap<String, Option<&'static Language>>, String> {
    let mut output = BTreeMap::new();
    for (key, value) in source {
        let target = match value.as_str() {
            Some("plain") => None,
            Some(id) => Some(
                Language::by_id(id)
                    .ok_or_else(|| format!("unknown language {id:?} for {key:?}"))?,
            ),
            None => return Err(format!("{key:?}: expected a language ID")),
        };
        let key = if fold { key.to_ascii_lowercase() } else { key };
        if key.is_empty()
            || key.contains('/')
            || key.as_bytes().contains(&0)
            || (fence && key.chars().any(char::is_whitespace))
            || (fold && !fence && key.contains('.'))
            || (fence && matches!(key.as_str(), "text" | "plain"))
        {
            return Err(format!("invalid filename, extension or fence key {key:?}"));
        }
        if output.insert(key.clone(), target).is_some() {
            return Err(format!("duplicate association {key:?}"));
        }
    }
    Ok(output)
}

/// Parse the sixteen portable ANSI names plus explicit six-digit RGB.
fn color(value: &str) -> Option<Foreground> {
    if let Some(hex) = value.strip_prefix('#') {
        if hex.len() != 6 || !hex.as_bytes().iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let rgb = u32::from_str_radix(hex, 16).ok()?;
        return Some(Foreground::Rgb(
            (rgb >> 16) as u8,
            (rgb >> 8) as u8,
            rgb as u8,
        ));
    }
    let names = [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "bright-black",
        "bright-red",
        "bright-green",
        "bright-yellow",
        "bright-blue",
        "bright-magenta",
        "bright-cyan",
        "bright-white",
    ];
    names
        .iter()
        .position(|name| *name == value)
        .map(|index| Foreground::Ansi(index as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `highlighting.toml` example in the README, read from the README
    /// itself so the two cannot drift apart.
    fn readme_example() -> &'static str {
        let readme = include_str!("../../README.md");
        let start = readme
            .find("```toml\ndefault_theme")
            .expect("README highlighting example")
            + "```toml\n".len();
        let end = start + readme[start..].find("```").unwrap();
        &readme[start..end]
    }

    fn id(language: Option<&'static Language>) -> Option<&'static str> {
        language.map(|language| language.id)
    }

    /// The README's example loads as documented: the theme with its ANSI
    /// names and RGB colors over the dark base, the default theme, the
    /// basename and folded extension associations, and the fence alias.
    #[test]
    fn readme_example_parses() {
        let config = Config::parse(readme_example()).unwrap();
        assert_eq!(config.default_theme.as_deref(), Some("Ocean"));
        assert_eq!(
            config.themes().collect::<Vec<_>>(),
            ["Dark", "Light", "Ocean"]
        );
        let ocean = config.palette("Ocean").unwrap();
        let dark = Palette::built_in(false);
        assert_eq!(
            ocean.color(Category::Keyword),
            Foreground::Rgb(0x68, 0xD5, 0xF7)
        );
        assert_eq!(ocean.color(Category::Comment), Foreground::Ansi(8));
        assert_eq!(ocean.color(Category::Heading2), Foreground::Ansi(14));
        assert_eq!(ocean.color(Category::ListMarker), Foreground::Ansi(11));
        assert_eq!(ocean.color(Category::QuoteMarker), Foreground::Ansi(12));
        assert_eq!(ocean.color(Category::String), dark.color(Category::String));
        assert_eq!(id(config.detect(Path::new("dir/.env"))), Some("ini"));
        assert_eq!(id(config.detect(Path::new("todo.NOTES"))), Some("markdown"));
        assert_eq!(id(config.detect(Path::new("main.rs"))), Some("rust"));
        assert_eq!(id(config.rules.fence("RS-example")), Some("rust"));
        assert_eq!(id(config.rules.fence("python")), Some("python"));
        assert_eq!(config.rules.fence("Text"), None);
        assert_eq!(config.rules.fence("PLAIN"), None);
    }

    /// Every ANSI name and bright variant maps to its palette index, and a
    /// malformed color is refused.
    #[test]
    fn colors_accept_ansi_names_and_rgb() {
        for (index, name) in [
            "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(color(name), Some(Foreground::Ansi(index as u8)));
            assert_eq!(
                color(&format!("bright-{name}")),
                Some(Foreground::Ansi(index as u8 + 8))
            );
        }
        assert_eq!(color("#00ff7F"), Some(Foreground::Rgb(0, 255, 127)));
        for bad in ["#fff", "#12345g", "#1234567", "Red", "bright", "", "grey"] {
            assert_eq!(color(bad), None, "{bad:?}");
        }
    }

    /// A theme's `markup`, `punctuation`, `list_marker` and `code` overrides
    /// flow to the categories that have none of their own.
    #[test]
    fn overrides_flow_to_dependent_categories() {
        let config = Config::parse(
            "[themes.T]\nbase = \"light\"\n[themes.T.colors]\n\
             markup = \"red\"\nheading_3 = \"blue\"\npunctuation = \"green\"\n\
             list_marker = \"yellow\"\ncode = \"#010203\"\n",
        )
        .unwrap();
        let theme = config.palette("T").unwrap();
        assert_eq!(theme.color(Category::Heading1), Foreground::Ansi(1));
        assert_eq!(theme.color(Category::Link), Foreground::Ansi(1));
        assert_eq!(theme.color(Category::Heading3), Foreground::Ansi(4));
        assert_eq!(theme.color(Category::QuoteMarker), Foreground::Ansi(2));
        assert_eq!(theme.color(Category::ListMarker), Foreground::Ansi(3));
        assert_eq!(
            theme.color(Category::OrderedListMarker),
            Foreground::Ansi(3)
        );
        assert_eq!(
            theme.color(Category::FenceLanguage),
            Foreground::Rgb(1, 2, 3)
        );
        assert_eq!(
            theme.color(Category::Keyword),
            Palette::built_in(true).color(Category::Keyword)
        );
    }

    /// Each invalid configuration is refused with a message naming the
    /// problem; nothing is partly applied.
    #[test]
    fn invalid_configurations_are_refused_with_their_reason() {
        for (text, expected) in [
            ("[themes.dark]\nbase = \"dark\"\n", "reserved theme name"),
            ("[themes.Light]\nbase = \"dark\"\n", "reserved theme name"),
            (
                "[themes.T]\nbase = \"grey\"\n",
                "base must be dark or light",
            ),
            ("[themes.T]\n", "base must be dark or light"),
            ("themes = 1\n", "themes: expected a table"),
            (
                "[themes.T]\nbase = \"dark\"\n[themes.T.colors]\nkeyword = \"pink\"\n",
                "expected an ANSI color name or #RRGGBB",
            ),
            (
                "[themes.T]\nbase = \"dark\"\n[themes.T.colors]\nkeywords = \"red\"\n",
                "unknown category",
            ),
            ("[themes.T]\nbase = \"dark\"\nextra = 1\n", "T: unknown key"),
            ("default_theme = \"Ocean\"\n", "default_theme must name"),
            ("default_theme = 3\n", "default_theme must name"),
            (
                "[files.extensions]\nRS = \"rust\"\nrs = \"c\"\n",
                "duplicate association",
            ),
            (
                "[files.extensions]\n\"tar.gz\" = \"rust\"\n",
                "invalid filename",
            ),
            ("[files.names]\n\"a/b\" = \"rust\"\n", "invalid filename"),
            ("[files.names]\n\".env\" = \"cobol\"\n", "unknown language"),
            ("[files.names]\n\".env\" = 1\n", "expected a language ID"),
            ("[fences.aliases]\ntext = \"rust\"\n", "invalid filename"),
            (
                "[fences.aliases]\n\"my lang\" = \"rust\"\n",
                "invalid filename",
            ),
            ("[files]\nother = 1\n", "files: unknown key"),
            ("[fences]\nother = 1\n", "fences: unknown key"),
            ("colour = 1\n", "highlighting: unknown key"),
            ("[themes\n", "line 1"),
        ] {
            let error = Config::parse(text).unwrap_err();
            assert!(error.contains(expected), "{text:?}: {error}");
        }
        // A basename is matched exactly, but `plain` is a valid target.
        let config = Config::parse("[files.names]\n\"Makefile.rs\" = \"plain\"\n").unwrap();
        assert_eq!(config.detect(Path::new("Makefile.rs")), None);
        assert_eq!(id(config.detect(Path::new("makefile.rs"))), Some("rust"));
    }

    /// Loading reads only regular files and caps everything it reads at
    /// 256 KiB: a FIFO is refused without blocking, and an over-long query
    /// set is refused. Missing files are the defaults.
    #[test]
    fn load_refuses_special_files_and_oversized_sources() {
        let root = tempfile::tempdir().unwrap();
        let config = Config::load(root.path()).unwrap();
        assert!(config.default_theme.is_none());
        assert!(config.rules.queries.is_empty());
        let query = root.path().join(query_path("rust"));
        std::fs::create_dir_all(query.parent().unwrap()).unwrap();
        std::fs::write(&query, "(identifier) @variable").unwrap();
        std::fs::write(
            root.path().join("highlighting.toml"),
            "default_theme = \"Light\"\n",
        )
        .unwrap();
        let config = Config::load(root.path()).unwrap();
        assert_eq!(config.default_theme.as_deref(), Some("Light"));
        assert_eq!(
            config.rules.queries.get("rust").map(String::as_str),
            Some("(identifier) @variable")
        );
        // One byte over the combined limit.
        let filler = SOURCE_LIMIT - "default_theme = \"Light\"\n".len() + 1;
        std::fs::write(&query, "x".repeat(filler)).unwrap();
        let error = Config::load(root.path()).unwrap_err();
        assert!(error.to_string().contains("exceeds 256 KiB"), "{error}");
        std::fs::write(&query, "x".repeat(filler - 1)).unwrap();
        assert!(Config::load(root.path()).is_ok());
        // A FIFO in place of the configuration file. The load runs on its
        // own thread, so one that blocked opening the FIFO fails this test
        // instead of hanging it; a writer then releases the stuck open.
        let fifo = root.path().join("highlighting.toml");
        std::fs::remove_file(&fifo).unwrap();
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let directory = root.path().to_owned();
        let loading = std::thread::spawn(move || {
            let _ = sender.send(Config::load(&directory).map(drop));
        });
        let result = receiver.recv_timeout(crate::test_support::timeout());
        if result.is_err() {
            drop(std::fs::OpenOptions::new().write(true).open(&fifo));
        }
        loading.join().unwrap();
        let error = result.expect("loading blocked on the FIFO").unwrap_err();
        assert!(
            error.to_string().contains("expected a regular file"),
            "{error}"
        );
        // A directory in place of a query file.
        std::fs::remove_file(root.path().join("highlighting.toml")).unwrap();
        std::fs::remove_file(&query).unwrap();
        std::fs::create_dir(&query).unwrap();
        assert!(Config::load(root.path()).is_err());
    }
}
