//! How the catalog is kept while ede runs and after it has quit: a base with
//! one block per change, and the format of ede 0.4 at rest.
//!
//! That a change leaves the records that ede 0.4 would have written is checked
//! for every change of every test (see [`ede_0_4`](super::ede_0_4)).

use super::{
    closing::tests::{batch, create, named, options, scratch},
    maintenance::objects_of,
    placement::tests::Fixture,
    *,
};
use crate::recovery::{
    FaultInjector, IoPoint, View,
    catalog::{
        Binding, Form, NamedVersion, SavedView, StreamSource, TabKind, codec,
        image::{Activity, LOOKS},
        journal,
    },
    profile::{settle, transact, transact_tab},
};
use std::{
    io::Write,
    os::unix::fs::{FileExt, MetadataExt},
    sync::{Arc, Barrier},
};

/// Refuses the calls that a test asks for.
#[derive(Debug, Default)]
struct Script(Mutex<Vec<(IoPoint, usize, usize)>>);

impl Script {
    /// At `point`, let `pass` calls go on and refuse the next `refuse`.
    fn refuse(&self, point: IoPoint, pass: usize, refuse: usize) {
        self.0.lock().unwrap().push((point, pass, refuse));
    }

    /// Whether everything was refused that should be.
    fn is_over(&self) -> bool {
        self.0.lock().unwrap().iter().all(|(.., left)| *left == 0)
    }

    /// Refuse nothing more.
    fn end(&self) {
        self.0.lock().unwrap().clear();
    }
}

impl FaultInjector for Script {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        for (at, pass, refuse) in self.0.lock().unwrap().iter_mut() {
            if *at != point {
                continue;
            }
            if *pass > 0 {
                *pass -= 1;
            } else if *refuse > 0 {
                *refuse -= 1;
                return Err(io::Error::other(format!("refused {point:?}")));
            }
        }
        Ok(())
    }
}

/// The same profile with faults.
fn with(options: &Options, script: &Arc<Script>) -> Options {
    Options {
        faults: Some(script.clone()),
        ..options.clone()
    }
}

fn catalog(options: &Options) -> PathBuf {
    options.root.join("catalog")
}

fn bytes(options: &Options) -> Vec<u8> {
    fs::read(catalog(options)).unwrap()
}

/// What a start would read: the generation and the records.
fn saved(options: &Options) -> (u64, Vec<Record>) {
    contents(&Image::read(&catalog(options)).unwrap())
}

fn contents(image: &Image) -> (u64, Vec<Record>) {
    let rows = image.records().iter().cloned();
    (image.generation(), rows.collect())
}

/// What the Instance has in memory, once it has looked at the file.
fn known(registry: &Registry) -> (u64, Vec<Record>) {
    contents(&registry.catalog.observe().unwrap())
}

fn activity(registry: &Registry) -> Activity {
    registry.catalog.image.lock().unwrap().activity.clone()
}

/// The names of the sessions but for `default`.
fn names(rows: &[Record]) -> Vec<String> {
    let sessions = rows.iter().filter_map(|row| match row {
        Record::Session(session) => session.name.clone(),
        _ => None,
    });
    sessions.collect()
}

fn creation(name: &str) -> Change {
    Change::Create {
        name: name.into(),
        folder: None,
        server: None,
    }
}

fn renaming(session: &mut Session, name: String) -> Change {
    Change::Rename {
        id: session.id,
        expected_name: session.name.replace(name.clone()),
        name,
    }
}

/// The folders of all Instances of the profile, running or not.
fn instances(options: &Options) -> Vec<PathBuf> {
    fs::read_dir(options.root.join("instances"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

/// A catalog after a change.
struct Step {
    /// Where the change's block ends in the file.
    end: usize,
    generation: u64,
    rows: Vec<Record>,
}

impl Step {
    /// A file that has only a base with these records.
    fn base(&self) -> Vec<u8> {
        let mut records = Vec::new();
        for row in &self.rows {
            codec::write_record(&mut records, row.clone()).unwrap();
        }
        let (count, length) = (self.rows.len() as u64, records.len() as u64);
        let mut base = journal::header(self.generation, count, length).to_vec();
        base.append(&mut records);
        base
    }
}

/// Make changes of every kind, and return the last file and what it was after
/// each. The first step is the one before the first change.
fn history(rounds: usize) -> (Fixture, Vec<u8>, Vec<Step>) {
    let mut work = Fixture::new("abc");
    // A new file, whose base has all that the fixture has done.
    {
        let mut catalog = work.registry.catalog.verify().unwrap();
        catalog.compact(&work.options, Form::Journal).unwrap();
    }
    let mut steps = Vec::new();
    let step = |work: &Fixture| {
        let (generation, rows) = saved(&work.options);
        Step {
            end: work.bytes().len(),
            generation,
            rows,
        }
    };
    steps.push(step(&work));
    for round in 0..rounds {
        let mut change = |change: fn(&mut Fixture, usize)| {
            change(&mut work, round);
            steps.push(step(&work));
        };
        // The receipt of an Instance that no longer runs, which goes with the
        // next change.
        change(|work, round| {
            let mut other = Registry::open(work.options.clone()).unwrap();
            transact(&mut other, creation(&format!("Other {round}"))).unwrap();
        });
        change(|work, _| {
            named(&mut work.registry, work.session, Path::new("/x"));
        });
        change(|work, _| {
            scratch(&mut work.registry, work.session, "text");
        });
        change(|work, _| {
            let stream = TabChange::Add {
                session: work.session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Stream(StreamSource::Follow, "log".into()),
            };
            transact_tab(&mut work.registry, stream).unwrap();
        });
        change(|work, _| {
            work.place("b", PlaceTo::Pinned).unwrap();
        });
        change(|work, _| {
            work.grouped("ax", "Docs");
        });
        change(|work, _| {
            let rename = Change::RenameGroup {
                session: work.session,
                id: work.group("Docs").id,
                expected_name: "Docs".into(),
                name: "Notes".into(),
            };
            work.change(rename).unwrap();
        });
        change(|work, _| {
            let collapse = Change::GroupView {
                session: work.session,
                collapsed: vec![(work.group("Notes").id, true)],
            };
            work.change(collapse).unwrap();
        });
        change(|work, _| {
            let row = work.row("c");
            let view = SavedView {
                binding: Binding::Named(NamedVersion {
                    device: 1,
                    inode: 2,
                    len: 3,
                    modified: (4, 5),
                    changed: (6, 7),
                }),
                view: View::default(),
            };
            let views = Change::Views(ViewBatch {
                session: work.session,
                focus: Some(row.id),
                views: vec![(TabAuthority::from(&row), view)],
            });
            work.change(views).unwrap();
        });
        change(|work, _| {
            let retarget = Change::RetargetPaths {
                spellings: vec![("/x".into(), "/y".into())],
                server: None,
            };
            work.change(retarget).unwrap();
        });
        change(|work, round| {
            let create = Change::Create {
                name: String::new(),
                folder: Some(work.options.root.join("project").join(round.to_string())),
                server: None,
            };
            work.change(create).unwrap();
        });
        change(|work, round| {
            let root = work.options.root.join("project").join(round.to_string());
            let sessions = work.registry.page(None).unwrap();
            let mut folders = sessions.into_iter().filter(|session| {
                let folder = session.folder.as_ref();
                folder.is_some_and(|folder| folder.root == root)
            });
            let panel = Change::FolderPanel {
                id: folders.next().unwrap().id,
                panel: FolderPanel {
                    expanded: vec!["src".into()],
                    ..FolderPanel::default()
                },
            };
            work.change(panel).unwrap();
        });
        change(|work, round| {
            let sessions = work.registry.page(None).unwrap();
            let name = format!("Other {round}");
            let mut other = sessions
                .into_iter()
                .find(|session| session.name.as_ref() == Some(&name))
                .unwrap();
            let rename = renaming(&mut other, format!("Another {round}"));
            work.change(rename).unwrap();
        });
        change(|work, round| {
            let name = format!("Another {round}");
            let sessions = work.registry.page(None).unwrap();
            let other = sessions
                .iter()
                .find(|session| session.name.as_ref() == Some(&name));
            let here = sessions.iter().find(|session| session.id == work.session);
            let row = work.row("c");
            let to_other = Change::Move(MoveBatch {
                source: (work.session, here.unwrap().membership),
                destination: (other.unwrap().id, other.unwrap().membership),
                items: vec![MoveItem {
                    at: TabAuthority::from(&row),
                    base: None,
                    checkpoint: None,
                }],
                group: None,
            });
            work.change(to_other).unwrap();
        });
        change(|work, round| {
            let name = format!("Another {round}");
            let sessions = work.registry.page(None).unwrap();
            let other = sessions
                .iter()
                .find(|session| session.name.as_ref() == Some(&name));
            let survey = work.registry.close_survey(other.unwrap().id).unwrap();
            let here = sessions.iter().find(|session| session.id == work.session);
            work.change(batch(&survey, here)).unwrap();
        });
        change(|work, _| {
            named(&mut work.registry, work.session, Path::new("/c"));
        });
        change(|work, _| {
            let dissolve = Change::Dissolve {
                session: work.session,
                section: Section::Pinned,
            };
            work.change(dissolve).unwrap();
        });
        change(|work, _| {
            work.place("a", PlaceTo::Ungrouped).unwrap();
        });
        change(|work, _| {
            let at = TabAuthority::from(&work.row("y"));
            let remove = Change::Tab(TabChange::Remove {
                at,
                content: None,
                kept: Vec::new(),
            });
            work.change(remove).unwrap();
        });
    }
    let bytes = work.bytes();
    let ends = steps.iter().map(|step| step.end);
    assert!(
        ends.is_sorted_by(|a, b| a < b),
        "one file with one block each"
    );
    (work, bytes, steps)
}

/// A profile whose catalog a test writes itself. Nothing has it open.
struct Lab {
    _directory: tempfile::TempDir,
    options: Options,
}

impl Lab {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        drop(Registry::open(options.clone()).unwrap());
        Self {
            _directory: directory,
            options,
        }
    }

    /// Load `bytes` as a start does.
    fn load(&self, bytes: &[u8]) -> io::Result<Image> {
        fs::write(catalog(&self.options), bytes).unwrap();
        Image::load(&self.options)
    }

    /// `bytes` load as `step`, which the first `end` of them hold. The rest is
    /// cut off.
    #[track_caller]
    fn loads(&self, bytes: &[u8], step: &Step, end: usize, case: impl Fn() -> String) {
        let image = self
            .load(bytes)
            .unwrap_or_else(|error| panic!("{}: {error}", case()));
        let same = image.generation() == step.generation && image.records().iter().eq(&step.rows);
        assert!(same, "{}: another state", case());
        let length = fs::metadata(catalog(&self.options)).unwrap().len();
        assert_eq!(length, end as u64, "{}", case());
    }

    /// `bytes` are refused as damage and stay as they are.
    #[track_caller]
    fn refuses(&self, contents: &[u8], message: &str, case: impl Fn() -> String) {
        let Err(error) = self.load(contents) else {
            panic!("{}: accepted", case());
        };
        if !message.is_empty() {
            assert_eq!(error.to_string(), message, "{}", case());
        }
        assert!(bytes(&self.options) == contents, "{}: changed", case());
    }
}

const DAMAGED: &str = "Recovery catalog is damaged or truncated; existing data retained";

/// C2: a change that was cut off anywhere, by the end of its Instance or of
/// the computer, was not made. All that came before it is there.
#[test]
fn a_change_that_was_cut_off_was_not_made() {
    let (_work, bytes, steps) = history(3);
    assert!(steps.len() > 50, "{}", steps.len());
    let lab = Lab::new();
    lab.loads(&bytes, steps.last().unwrap(), bytes.len(), || "all".into());
    for (index, pair) in steps.windows(2).enumerate() {
        let [before, after] = pair else {
            unreachable!()
        };
        // Whatever came before is the same as a base, and quicker to read.
        let mut file = before.base();
        let start = file.len();
        file.extend(&bytes[before.end..after.end]);
        for cut in start..file.len() {
            let case = || format!("change {index}, cut at {}", cut - start);
            lab.loads(&file[..cut], before, start, case);
        }
        lab.loads(&file, after, file.len(), || format!("change {index}"));
        // The next change goes where the cut one was.
        let half = &file[..start.midpoint(file.len())];
        fs::write(catalog(&lab.options), half).unwrap();
        let mut registry = Registry::open(lab.options.clone()).unwrap();
        transact(&mut registry, creation("after the cut")).unwrap();
        let (generation, rows) = saved(&lab.options);
        assert_eq!(generation, before.generation + 1);
        assert!(names(&rows).contains(&"after the cut".into()));
        assert_eq!(known(&registry), (generation, rows));
    }
}

/// C3: bytes that cannot be read are an unfinished change only at the end. In
/// front of a change that can be read they are damage: that one may have been
/// reported as made.
#[test]
fn damage_in_front_of_a_change_is_refused() {
    let (_work, bytes, steps) = history(3);
    assert!(steps.len() > 50, "{}", steps.len());
    let lab = Lab::new();
    for (index, pair) in steps.windows(2).enumerate() {
        let [before, after] = pair else {
            unreachable!()
        };
        let mut file = before.base();
        let start = file.len();
        file.extend(&bytes[before.end..]);
        for at in start..start + after.end - before.end {
            file[at] ^= 0xff;
            let case = || format!("byte {} of change {index}", at - start);
            if after.end < bytes.len() {
                lab.refuses(&file, DAMAGED, case);
            } else {
                lab.loads(&file, before, start, case);
            }
            file[at] ^= 0xff;
        }
    }
}

/// C3: what an interrupted append can leave at the end, and what it cannot.
#[test]
fn only_what_an_append_can_leave_is_cut_off() {
    let (_work, bytes, steps) = history(1);
    let lab = Lab::new();
    let [.., before, last] = &steps[..] else {
        unreachable!()
    };
    let (whole, block) = (&bytes[..], &bytes[before.end..]);
    let with = |tail: &[u8]| [whole, tail].concat();
    for zeros in [1, 12, 4096, 4 << 20] {
        let tail = vec![0; zeros];
        lab.loads(&with(&tail), last, last.end, || format!("{zeros} zeros"));
    }
    let longest = journal::MAX_BLOCK_BYTES;
    let tail = vec![7; longest];
    lab.loads(&with(&tail), last, last.end, || "the longest".into());
    lab.refuses(&with(&vec![7; longest + 1]), DAMAGED, || "too long".into());
    // The pages that a block crosses reach the disk in any order.
    let mut torn = whole.to_vec();
    let half = before.end + block.len() / 2;
    torn[before.end..half].fill(0);
    let case = || "zeros and a later part".into();
    lab.loads(&torn, before, before.end, case);

    // Blocks that are whole and say something that cannot be.
    let next = last.generation + 1;
    let put = |record| journal::encode(next, &[Operation::Put(record)]).unwrap();
    lab.refuses(&with(block), DAMAGED, || "the same block again".into());
    let receipt = Record::Receipt(Receipt {
        instance: Id(1),
        request: Id(2),
        generation: 1,
    });
    let skipped = journal::encode(next + 1, &[Operation::Put(receipt.clone())]).unwrap();
    lab.refuses(&with(&skipped), DAMAGED, || {
        "a generation is missing".into()
    });
    let stranger = Operation::Remove(Key::Tab(Id(1)));
    let stranger = journal::encode(next, &[stranger]).unwrap();
    let reference = "Session catalog has an invalid reference";
    lab.refuses(&with(&stranger), reference, || "no such tab".into());
    let mut unknown = put(receipt);
    // After the prefix, the generation, the count, "put" and the length.
    let kind = journal::PREFIX_BYTES + 8 + 4 + 1 + 4;
    unknown[kind] = 99;
    let check = unknown.len() - 4;
    let crc = journal::crc32(&unknown[..check]);
    unknown[check..].copy_from_slice(&crc.to_le_bytes());
    lab.refuses(&with(&unknown), "Unknown session record kind", || {
        "a kind of a later version".into()
    });
    let Record::Session(session) = &last.rows[0] else {
        panic!("default is first");
    };
    let clash = |session: &Session| {
        put(Record::Session(Session {
            id: Id(7),
            ..session.clone()
        }))
    };
    let invalid = "Invalid session catalog record";
    lab.refuses(&with(&clash(session)), invalid, || {
        "a second default".into()
    });
    let Some(Record::Session(work)) = last.rows.iter().find(
        |row| matches!(row, Record::Session(session) if session.name.as_deref() == Some("Work")),
    ) else {
        panic!("the fixture has a session");
    };
    let duplicate = "Duplicate session catalog metadata";
    lab.refuses(&with(&clash(work)), duplicate, || "a name twice".into());
}

/// C3: a damaged base is refused, and nothing is removed from the profile.
#[test]
fn a_damaged_base_is_refused() {
    let (work, bytes, steps) = history(1);
    let lab = Lab::new();
    let base = steps[0].end;
    for at in 0..journal::HEADER_BYTES {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0xff;
        lab.refuses(&flipped, "", || format!("byte {at} of the header"));
    }
    for cut in 0..base {
        lab.refuses(&bytes[..cut], "", || format!("a base cut at {cut}"));
    }
    for at in journal::HEADER_BYTES..base {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0xff;
        // Not every byte has a check, as in ede 0.4: a letter of a name can
        // change. Whatever is read or refused, the file stays.
        let _ = lab.load(&flipped);
        assert!(self::bytes(&lab.options) == flipped, "byte {at}");
    }
    // Nothing refers to this object, so a start that can read removes it.
    let stray = work.options.object_path(Id(8), Id(9));
    fs::write(&stray, "text").unwrap();
    for (at, removed) in [(base + 20, false), (bytes.len() - 1, true)] {
        let mut flipped = bytes.clone();
        flipped[at] ^= 0xff;
        fs::write(catalog(&work.options), &flipped).unwrap();
        assert_eq!(Registry::open(work.options.clone()).is_ok(), removed);
        assert_eq!(!stray.exists(), removed);
    }
    // Its Instance goes on with what it has, and leaves nothing half done.
    fs::write(catalog(&work.options), &bytes).unwrap();
}

/// C4: a change that could not be written was not made. When what was written
/// of it cannot be removed either, whoever comes next does that, and never
/// what another Instance has written since.
#[test]
fn a_failed_append_leaves_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let script = Arc::new(Script::default());
    let mut one = Registry::open(with(&options, &script)).unwrap();
    let mut two = Registry::open(options.clone()).unwrap();
    transact(&mut one, creation("One")).unwrap();
    let before = bytes(&options);

    script.refuse(IoPoint::JournalWrite, 0, 1);
    let error = transact(&mut one, creation("Lost")).unwrap_err();
    assert_eq!(error.to_string(), "refused JournalWrite");
    assert!(bytes(&options) == before);
    assert_eq!(known(&one), saved(&options));

    script.refuse(IoPoint::JournalWrite, 0, 1);
    script.refuse(IoPoint::JournalCut, 0, 1);
    transact(&mut one, creation("Lost")).unwrap_err();
    assert!(script.is_over());
    let left = bytes(&options);
    assert!(left.len() > before.len() && left.starts_with(&before));
    transact(&mut two, creation("Two")).unwrap();
    let after = bytes(&options);
    assert_eq!(names(&known(&one).1), ["One", "Two"]);
    assert!(bytes(&options) == after, "the other one's change stays");
    transact(&mut one, creation("Three")).unwrap();
    for registry in [&one, &two] {
        assert_eq!(known(registry), saved(&options));
    }
    assert_eq!(names(&saved(&options).1), ["One", "Two", "Three"]);
}

/// C4: after a failed sync another one proves nothing, so a change is
/// confirmed by a new file, or taken back.
#[test]
fn a_failed_sync_is_answered_with_a_new_file() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let script = Arc::new(Script::default());
    let mut one = Registry::open(with(&options, &script)).unwrap();
    let inode = || fs::metadata(catalog(&options)).unwrap().ino();
    let before = inode();

    script.refuse(IoPoint::JournalSync, 0, 1);
    let status = one.change(Id::fresh().unwrap(), creation("One")).unwrap();
    assert!(matches!(status, ChangeStatus::Committed(2)));
    assert_ne!(inode(), before);
    assert_eq!(activity(&one).compactions, 2, "the start and this");
    assert_eq!(names(&saved(&options).1), ["One"]);

    // Without a new file it is taken back, and a start does not find it.
    let before = bytes(&options);
    script.refuse(IoPoint::JournalSync, 0, 1);
    script.refuse(IoPoint::Publish, 1, 1);
    let request = Id::fresh().unwrap();
    let error = one.change(request, creation("Lost")).unwrap_err();
    assert_eq!(error.to_string(), "refused JournalSync");
    assert!(script.is_over());
    assert_eq!(one.pending(), None);
    assert!(bytes(&options) == before);
    assert_eq!(known(&one), saved(&options));
    transact(&mut one, creation("Two")).unwrap();
    assert_eq!(names(&saved(&options).1), ["One", "Two"]);
}

/// C4: a change that can be neither confirmed nor taken back is made for every
/// Instance and reported as open. It is resolved by a new file and nothing
/// less, and until then nothing that it replaced is removed.
#[test]
fn a_change_that_cannot_be_taken_back_stays_open() {
    for refused in [IoPoint::JournalCut, IoPoint::JournalSync] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        let script = Arc::new(Script::default());
        let mut one = Registry::open(with(&options, &script)).unwrap();
        let mut two = Registry::open(options.clone()).unwrap();
        let session = one.page(None).unwrap()[0].id;
        let tab = scratch(&mut one, session, "text");
        let (creator, object) = objects_of(&tab).next().unwrap();
        let object = options.object_path(creator, object);
        let TabKind::Scratch { content, .. } = tab.kind else {
            unreachable!()
        };
        // The sync of the change, a new file twice, and then the cut or the
        // sync after it.
        let cut = usize::from(refused == IoPoint::JournalCut);
        script.refuse(IoPoint::JournalCut, 0, cut);
        script.refuse(IoPoint::JournalSync, 0, 2 - cut);
        script.refuse(IoPoint::Publish, 1, 2);
        let request = Id::fresh().unwrap();
        let remove = Change::Tab(TabChange::Remove {
            at: TabAuthority::from(&tab),
            content: Some(content),
            kept: Vec::new(),
        });
        let status = one.change(request, remove).unwrap();
        assert!(matches!(status, ChangeStatus::Uncertain { .. }));
        assert_eq!(one.pending(), Some(request));
        let generation = saved(&options).0;
        assert_eq!(one.unconfirmed(request), Some(generation));
        assert!(object.exists());

        // The other one's change goes behind it. The disk works again, but
        // what this Instance asked it for is lost.
        transact(&mut two, creation("Two")).unwrap();
        let error = one.resolve(request).unwrap_err();
        assert_eq!(error.to_string(), "refused Publish");
        assert!(script.is_over());
        assert!(object.exists());
        assert_eq!(one.pending(), Some(request));
        assert_eq!(one.resolve(request).unwrap(), generation);
        assert!(!object.exists());
        assert_eq!(names(&saved(&options).1), ["Two"]);
        for registry in [&one, &two] {
            assert_eq!(known(registry), saved(&options));
        }
    }
}

/// C4: nothing is done on the strength of another Instance's change that the
/// disk does not confirm, and a second sync does not confirm it.
#[test]
fn a_change_of_another_instance_is_confirmed_before_it_is_used() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let script = Arc::new(Script::default());
    let one = Registry::open(with(&options, &script)).unwrap();
    let mut two = Registry::open(options.clone()).unwrap();
    let before = activity(&one);
    let generation = transact(&mut two, creation("Two")).unwrap();
    script.refuse(IoPoint::JournalSync, 0, 1);
    script.refuse(IoPoint::Publish, 0, 2);
    for _ in 0..2 {
        let error = one.snapshot(None, Some(1)).err().expect("refused");
        assert_eq!(error.to_string(), "refused Publish");
    }
    assert!(script.is_over());
    let view = one.snapshot(None, Some(1)).unwrap().unwrap();
    assert_eq!(view.generation, generation);
    let after = activity(&one);
    assert_eq!(after.compactions, before.compactions + 1);
    // What it had read before the sync failed proves nothing the next time.
    assert_eq!(after.loads, before.loads + 2);
    assert_eq!(known(&two), saved(&options));
}

/// C4: when a sync fails, the file may stop giving back what the disk did not
/// take. Another Instance then puts its own change in the place. That one is
/// not lost, whoever had read the first change, and the first one was not made.
#[test]
fn a_change_that_the_file_loses_was_not_made() {
    for (other, length) in [
        ("T", "shorter"),
        ("Two", "as long"),
        ("Two and more", "longer"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        let script = Arc::new(Script::default());
        let mut one = Registry::open(with(&options, &script)).unwrap();
        let mut two = Registry::open(options.clone()).unwrap();
        let mut reader = Registry::open(with(&options, &script)).unwrap();
        let session = one.page(None).unwrap()[0].id;
        let tab = scratch(&mut one, session, "text");
        let (creator, object) = objects_of(&tab).next().unwrap();
        let object = options.object_path(creator, object);
        for registry in [&two, &reader] {
            known(registry);
        }
        let start = bytes(&options).len();

        // Neither the change nor what the reader sees of it is confirmed.
        script.refuse(IoPoint::JournalSync, 0, 2);
        script.refuse(IoPoint::JournalCut, 0, 1);
        script.refuse(IoPoint::Publish, 1, 1);
        let request = Id::fresh().unwrap();
        let status = one.change(request, creation("One")).unwrap();
        assert!(matches!(status, ChangeStatus::Uncertain { .. }));
        assert_eq!(names(&known(&reader).1), ["One"]);
        assert!(script.is_over());
        let end = bytes(&options).len();
        let file = fs::OpenOptions::new()
            .write(true)
            .open(catalog(&options))
            .unwrap();
        file.write_all_at(&vec![0; end - start], start as u64)
            .unwrap();
        transact(&mut two, creation(other)).unwrap();
        let own = bytes(&options).len() - start;
        let expected = match length {
            "shorter" => own < end - start,
            "as long" => own == end - start,
            _ => own > end - start,
        };
        assert!(expected, "{length}: {own} and {}", end - start);

        assert_eq!(names(&known(&reader).1), [other], "{length}");
        transact(&mut reader, creation("Read")).unwrap();
        assert_eq!(names(&saved(&options).1), [other, "Read"], "{length}");
        assert_eq!(one.unconfirmed(request), None);
        assert_eq!(one.pending(), None);
        let error = one.resolve(request).unwrap_err();
        assert_eq!(error.to_string(), "The disk did not keep the change");
        assert!(object.exists());
        // The same request makes the change when it comes again.
        let status = one.change(request, creation("One")).unwrap();
        assert!(matches!(status, ChangeStatus::Committed(_)));
        for registry in [&one, &two, &reader] {
            assert_eq!(known(registry), saved(&options), "{length}");
        }
        assert_eq!(names(&saved(&options).1), [other, "Read", "One"]);
    }
}

/// C4: nor is an open change made because its own Instance asks first.
#[test]
fn an_open_change_ends_when_the_file_has_lost_it() {
    for first in ["another change", "resolve", "the same change"] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        let script = Arc::new(Script::default());
        let mut one = Registry::open(with(&options, &script)).unwrap();
        let start = bytes(&options);
        script.refuse(IoPoint::JournalSync, 0, 1);
        script.refuse(IoPoint::JournalCut, 0, 1);
        script.refuse(IoPoint::Publish, 1, 1);
        let request = Id::fresh().unwrap();
        one.change(request, creation("Lost")).unwrap();
        assert_eq!(one.pending(), Some(request));
        let file = fs::OpenOptions::new()
            .write(true)
            .open(catalog(&options))
            .unwrap();
        file.set_len(start.len() as u64).unwrap();
        let mut expected = vec!["Next"];
        match first {
            "resolve" => {
                one.resolve(request).unwrap_err();
            }
            "the same change" => {
                let status = one.change(request, creation("Again")).unwrap();
                assert!(matches!(status, ChangeStatus::Committed(_)));
                expected.insert(0, "Again");
            }
            // It says once that the first was lost.
            _ => {
                let error = transact(&mut one, creation("Next")).unwrap_err();
                assert_eq!(
                    error.to_string(),
                    "The disk did not keep an earlier change. Try again."
                );
            }
        }
        assert_eq!(one.pending(), None, "{first}");
        transact(&mut one, creation("Next")).unwrap();
        assert_eq!(names(&saved(&options).1), expected, "{first}");
        assert_eq!(known(&one), saved(&options));
    }
}

/// C4: a rename on disk stands when the disk does not keep its change, which
/// is then made again, until the disk takes it. It is not when the entry has
/// moved on since, or a tab has the new path.
#[test]
fn a_rename_that_stands_is_told_again() {
    for case in ["as it was", "renamed back", "a tab in the way"] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        let [from, to] = ["from", "to"].map(|name| directory.path().join(name));
        fs::write(&to, "text").unwrap();
        let script = Arc::new(Script::default());
        let mut one = Registry::open(with(&options, &script)).unwrap();
        let session = one.page(None).unwrap()[0].id;
        named(&mut one, session, &from);
        let start = bytes(&options).len();
        script.refuse(IoPoint::JournalSync, 0, 1);
        script.refuse(IoPoint::JournalCut, 0, 1);
        script.refuse(IoPoint::Publish, 1, 1);
        let spellings = vec![(from.clone(), to.clone())];
        let rename = Change::RetargetPaths {
            spellings: spellings.clone(),
            server: None,
        };
        let request = Id::fresh().unwrap();
        one.change(request, rename).unwrap();
        assert_eq!(one.pending(), Some(request));
        one.stand_by_rename(spellings, None);
        let file = fs::OpenOptions::new()
            .write(true)
            .open(catalog(&options))
            .unwrap();
        file.set_len(start as u64).unwrap();
        let mut expected = vec![from.clone()];
        match case {
            "renamed back" => fs::rename(&to, &from).unwrap(),
            "a tab in the way" => {
                let mut two = Registry::open(options.clone()).unwrap();
                named(&mut two, session, &to);
                expected.push(to.clone());
            }
            _ => {
                // The disk refuses the second attempt as well. The first of
                // the two new files is that of the change that is lost.
                script.refuse(IoPoint::JournalSync, 1, 1);
                script.refuse(IoPoint::Publish, 2, 1);
                let error = settle(&mut one).unwrap_err();
                assert_eq!(error.to_string(), "refused JournalSync");
                assert!(script.is_over());
                assert!(one.stands_by_rename());
                expected = vec![to.clone()];
            }
        }
        assert_eq!(settle(&mut one).unwrap(), case == "as it was", "{case}");
        assert!(!one.stands_by_rename());
        assert!(settle(&mut one).unwrap(), "it is told once");
        let view = one.snapshot(None, None).unwrap().unwrap();
        let paths: Vec<_> = view
            .tabs
            .into_iter()
            .map(|tab| match tab.kind {
                TabKind::Named { path, .. } => path,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(paths, expected, "{case}");
    }
}

/// C4: a change whose block is off the file, but maybe not off the disk, was
/// not made. The next look puts a new file in the place, also when it finds
/// nothing new.
#[test]
fn a_change_that_cannot_be_put_back_was_not_made() {
    for cut in [0, 1] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        let script = Arc::new(Script::default());
        let mut one = Registry::open(with(&options, &script)).unwrap();
        let view = one.snapshot(None, None).unwrap().unwrap();
        let before = bytes(&options);
        // The change, its sync, a new file, the cut and the sync of that, and
        // then half of the change once more, which may stay.
        script.refuse(IoPoint::JournalWrite, 1, 1);
        script.refuse(IoPoint::JournalSync, 0, 2);
        script.refuse(IoPoint::Publish, 1, 1);
        script.refuse(IoPoint::JournalCut, 1, cut);
        let error = transact(&mut one, creation("Lost")).unwrap_err();
        assert_eq!(error.to_string(), "refused JournalSync");
        assert!(script.is_over());
        assert_eq!(one.pending(), None);
        assert_eq!(bytes(&options) == before, cut == 0);
        let compactions = activity(&one).compactions;
        let news = one.snapshot(None, Some(view.generation)).unwrap();
        assert!(news.is_none());
        assert_eq!(activity(&one).compactions, compactions + 1);
        assert!(names(&saved(&options).1).is_empty());
        assert_eq!(known(&one), saved(&options));
    }
}

/// C5: two Instances that change the catalog at the same time lose nothing,
/// and each sees every change of the other once and in order.
#[test]
fn instances_at_the_same_time_see_each_others_changes_in_order() {
    const CHANGES: usize = 500;
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let start = Barrier::new(2);
    let run = |mut registry: Registry, name: &str| {
        let mut session = create(&mut registry, name);
        start.wait();
        let first = registry.catalog.observe().unwrap().generation();
        registry.catalog.image.lock().unwrap().activity = Activity::default();
        start.wait();
        let own: Vec<_> = (0..CHANGES)
            .map(|index| {
                let rename = renaming(&mut session, format!("{name} {index}"));
                transact(&mut registry, rename).unwrap()
            })
            .collect();
        start.wait();
        let state = known(&registry);
        let Activity {
            loads, followed, ..
        } = activity(&registry);
        assert_eq!(loads, 0, "blocks are enough");
        assert!(followed.is_sorted_by(|a, b| a < b));
        let mut seen = [own, followed].concat();
        seen.sort_unstable();
        // Generations are consecutive, whoever made the change.
        let all = first + 1..=first + 2 * CHANGES as u64;
        assert!(seen.into_iter().eq(all));
        // Neither quits before the other one has looked.
        start.wait();
        state
    };
    let [one, two] = [(); 2].map(|()| Registry::open(options.clone()).unwrap());
    let (one, two) = std::thread::scope(|scope| {
        let one = scope.spawn(|| run(one, "One"));
        let two = scope.spawn(|| run(two, "Two"));
        (one.join().unwrap(), two.join().unwrap())
    });
    assert_eq!(one, two);
    let mut last = names(&one.1);
    last.sort();
    assert_eq!(last, ["One 499", "Two 499"]);
}

/// C6: an Instance notices that another one has written a new file.
#[test]
fn a_new_file_is_noticed() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let one = Registry::open(options.clone()).unwrap();
    let mut two = Registry::open(options.clone()).unwrap();
    transact(&mut two, creation("Before")).unwrap();
    known(&one);
    let before = activity(&one);
    let compact = |registry: &Registry| {
        let mut catalog = registry.catalog.verify().unwrap();
        let written = catalog.compact(&options, Form::Journal).unwrap();
        written.confirmed().unwrap();
    };
    transact(&mut two, creation("Appended")).unwrap();
    compact(&two);
    transact(&mut two, creation("Behind")).unwrap();
    assert_eq!(known(&one), saved(&options));
    assert_eq!(names(&known(&one).1), ["Before", "Appended", "Behind"]);
    let after = activity(&one);
    assert_eq!(after.loads, before.loads + 1);
}

/// C8: looking at a catalog that has not changed reads nothing. One that was
/// replaced is noticed, also when the new file has the length and, on file
/// systems that give it out again at once, the number of the one before.
#[test]
fn an_unchanged_catalog_is_not_read_and_a_replaced_one_is() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let one = Registry::open(options.clone()).unwrap();
    let mut two = Registry::open(options.clone()).unwrap();
    let mut session = create(&mut two, "Name 0");
    let mut replace = |name: &str| {
        transact(&mut two, renaming(&mut session, name.into())).unwrap();
        let mut catalog = two.catalog.verify().unwrap();
        catalog.compact(&options, Form::Journal).unwrap();
        fs::metadata(super::store_tests::catalog(&options))
            .unwrap()
            .len()
    };
    let length = replace("Name 1");
    let generation = one.snapshot(None, None).unwrap().unwrap().generation;
    let before = activity(&one);
    for _ in 0..100 {
        assert!(one.snapshot(None, Some(generation)).unwrap().is_none());
    }
    assert_eq!(activity(&one), before);
    for name in ["Name 2", "Name 3"] {
        assert_eq!(replace(name), length);
    }
    assert_eq!(names(&known(&one).1), ["Name 3"]);
}

/// Whatever reads the list asks for what it has now. With a profile on a network disk
/// it could otherwise read what this computer remembers of it.
#[test]
fn every_read_of_the_list_is_a_fresh_one() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let looks = |read: &mut dyn FnMut()| {
        let before = LOOKS.get();
        read();
        LOOKS.get() - before
    };
    let one = Registry::open(options.clone()).unwrap();
    assert!(looks(&mut || drop(Registry::open(options.clone()).unwrap())) > 0);
    assert_eq!(looks(&mut || drop(saved(&options))), 1);
    assert_eq!(looks(&mut || drop(one.catalog.observe().unwrap())), 1);
    assert_eq!(looks(&mut || drop(one.catalog.verify().unwrap())), 1);
}

/// A profile on a network disk that two computers change in turn: no change takes the
/// place of another, and both see all of them. What a computer remembers of the list is
/// old by then: its length, its bytes, and which file it is.
#[test]
#[ignore = "needs a folder of an NFS server through two clients, EDE_HOST_A and EDE_HOST_B"]
fn two_computers_change_one_profile() {
    let hosts = ["EDE_HOST_A", "EDE_HOST_B"].map(|host| std::env::var_os(host).unwrap());
    let options = hosts.map(|host| options(Path::new(&host)));
    let mut registries = options
        .clone()
        .map(|options| Registry::open(options).unwrap());
    let mut made = Vec::new();
    for round in 0..6 {
        for host in 0..2 {
            for registry in &registries {
                known(registry);
            }
            let name = format!("{round} {}", ["A", "B"][host].repeat(1 + round * 7));
            transact(&mut registries[host], creation(&name)).unwrap();
            made.push(name);
            if round % 3 == 2 {
                let mut catalog = registries[host].catalog.verify().unwrap();
                catalog.compact(&options[host], Form::Journal).unwrap();
            }
            // The next one comes at once or a while later.
            thread::sleep(Duration::from_millis(round as u64 % 2 * 1_000));
        }
    }
    made.sort();
    for registry in &registries {
        let mut names = names(&known(registry).1);
        names.sort();
        assert_eq!(names, made);
    }
}

/// Changes that together need more room than the base are written as a new one.
#[test]
fn a_long_journal_is_written_anew() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut one = Registry::open(options.clone()).unwrap();
    let two = Registry::open(options.clone()).unwrap();
    let create = Change::Create {
        name: String::new(),
        folder: Some("/project".into()),
        server: None,
    };
    let generation = transact(&mut one, create).unwrap();
    let id = one.created_at(generation).unwrap();
    let compactions = activity(&one).compactions;
    let panel = |index: usize| {
        let folder = |n| PathBuf::from(format!("{index}-{n}-{}", "x".repeat(200)));
        Change::FolderPanel {
            id,
            panel: FolderPanel {
                expanded: (0..100).map(folder).collect(),
                ..FolderPanel::default()
            },
        }
    };
    let mut longest = 0;
    let mut index = 0;
    while activity(&one).compactions == compactions {
        longest = bytes(&options).len();
        transact(&mut one, panel(index)).unwrap();
        index += 1;
    }
    // The change that would have gone over the limit is in the new file.
    let limit = 1 << 20;
    assert!((limit - (64 << 10)..limit + 1024).contains(&longest));
    assert!(bytes(&options).len() < 64 << 10);
    assert_eq!(known(&two), known(&one));
    assert_eq!(known(&two), saved(&options));
}

/// C10: while an Instance runs the catalog has the journal's magic, which ede
/// 0.4 refuses. The last one to quit writes what ede 0.4 reads.
#[test]
fn the_last_instance_leaves_what_ede_0_4_reads() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut first = Registry::open(options.clone()).unwrap();
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
    let second = Registry::open(options.clone()).unwrap();
    let session = first.page(None).unwrap()[0].id;
    let tab = named(&mut first, session, Path::new("/kept.txt"));
    drop(first);
    assert_eq!(&bytes(&options)[..8], b"EDECAT03", "one is still running");
    drop(second);
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
    let next = Registry::open(options).unwrap();
    let view = next.snapshot(None, None).unwrap().unwrap();
    assert_eq!(view.tabs, [tab]);
}

/// C9: what ede 0.4 wrote comes back as it was when ede is opened and quit
/// again, except for the receipts of Instances that are gone. The fixture was
/// written by the code of that release.
#[test]
fn a_catalog_of_ede_0_4_comes_back_as_it_was() {
    let written = include_bytes!("../fixtures/catalog_0_4_0");
    let lab = Lab::new();
    let options = &lab.options;
    let read = || {
        let rows = ede_0_4::Reader::open(&catalog(options)).unwrap();
        let generation = rows.generation;
        (generation, rows.map(Result::unwrap).collect::<Vec<_>>())
    };
    fs::write(catalog(options), written).unwrap();
    let (generation, mut rows) = read();
    let every = rows.len();
    let registry = Registry::open(options.clone()).unwrap();
    assert_eq!(&bytes(options)[..8], b"EDECAT03");
    assert_eq!(names(&known(&registry).1), ["Work", "project"]);
    drop(registry);

    rows.retain(|row| !matches!(row, Record::Receipt(_)));
    assert_eq!(rows.len(), every - 2, "two were running");
    assert_eq!(read(), (generation, rows.clone()));
    let mut expected = written[..16].to_vec();
    expected.extend((rows.len() as u64).to_le_bytes());
    for row in rows {
        codec::write_record(&mut expected, row).unwrap();
    }
    assert!(bytes(options) == expected);
    ede_0_4::upgrade_locked(options).unwrap();
}

/// C12: ede 0.4 refuses the catalog of a running ede and leaves everything as
/// it is.
#[test]
fn ede_0_4_refuses_the_catalog_of_a_running_ede() {
    let work = Fixture::new("ab");
    let files = || {
        let mut found = Vec::new();
        let mut folders = vec![work.options.root.clone()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    true => folders.push(path.clone()),
                    false => found.push((path.clone(), fs::read(&path).unwrap())),
                }
                found.push((path, Vec::new()));
            }
        }
        found.sort();
        found
    };
    let before = files();
    let refused = ede_0_4::upgrade_locked(&work.options).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "Unsupported recovery catalog; existing data retained"
    );
    let refused = ede_0_4::Reader::open(&catalog(&work.options)).err();
    assert_eq!(refused.unwrap().to_string(), "Unsupported session catalog");
    assert!(files() == before);
}

/// Stage 04, C8: ede 0.4 takes back a catalog whose sessions have at most as
/// many tabs as it allowed, and refuses one with more. When the last tabs too
/// many are closed, it takes it back again.
#[test]
fn ede_0_4_refuses_a_session_with_too_many_tabs() {
    let lab = Lab::new();
    let path = catalog(&lab.options);
    let session = many::add_session(&lab.options, "Full", (0..ede_0_4::TABS).map(many::file));
    let restart = |add: usize, close: usize| {
        let mut registry = Registry::open(lab.options.clone()).unwrap();
        for n in 0..add {
            named(&mut registry, session, &PathBuf::from(format!("/{n}.txt")));
        }
        let view = registry.snapshot(Some(session), None).unwrap().unwrap();
        for tab in &view.tabs[..close] {
            let (at, content) = (tab.into(), None);
            let remove = Change::Tab(TabChange::Remove {
                at,
                content,
                kept: Vec::new(),
            });
            transact(&mut registry, remove).unwrap();
        }
        let tabs = view.tabs.len() - close;
        drop(registry);
        assert_eq!(&fs::read(&path).unwrap()[..8], b"EDECAT02");
        (tabs, ede_0_4::check_tab_count(&path))
    };
    let (tabs, checked) = restart(0, 0);
    assert_eq!((tabs, checked.unwrap()), (150, ()));
    let (tabs, checked) = restart(2, 0);
    let refused = checked.unwrap_err().to_string();
    assert_eq!(
        (tabs, &*refused),
        (152, "Session has too many ordinary tabs")
    );
    let (tabs, checked) = restart(0, 2);
    assert_eq!((tabs, checked.unwrap()), (150, ()));
}

/// The last Instance waits for the lock when it quits, but not for long.
#[test]
fn a_quit_waits_for_the_lock() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let registry = Registry::open(options.clone()).unwrap();
    let lock = private_open(&options.root.join("registry.lock"), false).unwrap();
    assert!(try_lock(&lock).unwrap());
    let quit = thread::spawn(move || drop(registry));
    thread::sleep(Duration::from_millis(50));
    assert!(!quit.is_finished());
    unlock(&lock);
    quit.join().unwrap();
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
    assert!(instances(&options).is_empty());

    let registry = Registry::open(options.clone()).unwrap();
    assert!(try_lock(&lock).unwrap());
    let start = Instant::now();
    drop(registry);
    assert!((EXIT_WAIT..EXIT_WAIT + Duration::from_secs(5)).contains(&start.elapsed()));
    unlock(&lock);
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
    drop(Registry::open(options.clone()).unwrap());
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
    assert!(instances(&options).is_empty());
}

/// Without room for a second file ede starts all the same, as 0.4 did, and
/// says so only when something has to be saved.
#[test]
fn a_full_disk_does_not_stop_a_start() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    transact(&mut registry, creation("Work")).unwrap();
    drop(registry);
    let before = bytes(&options);
    let script = Arc::new(Script::default());
    script.refuse(IoPoint::Publish, 0, 3);
    let mut registry = Registry::open(with(&options, &script)).unwrap();
    assert_eq!(registry.page(None).unwrap().len(), 2);
    let error = transact(&mut registry, creation("Lost")).unwrap_err();
    assert_eq!(error.to_string(), "refused Publish");
    assert!(bytes(&options) == before);
    script.end();
    transact(&mut registry, creation("Kept")).unwrap();
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
    assert_eq!(names(&saved(&options).1), ["Work", "Kept"]);
}

/// A start does nothing on the strength of a catalog that the disk does not
/// confirm, neither what the file has nor that it is the one in the folder.
#[test]
fn a_start_confirms_what_it_read() {
    for refused in [IoPoint::JournalSync, IoPoint::DirectorySync] {
        let directory = tempfile::tempdir().unwrap();
        let options = options(directory.path());
        drop(Registry::open(options.clone()).unwrap());
        let unused = options.object_path(Id(8), Id(9));
        fs::write(&unused, "text").unwrap();
        let script = Arc::new(Script::default());
        script.refuse(refused, 0, 1);
        script.refuse(IoPoint::Publish, 0, 2);
        assert!(Registry::open(with(&options, &script)).is_err());
        assert!(unused.exists(), "{refused:?}");
        assert!(instances(&options).is_empty());
        script.end();
        drop(Registry::open(with(&options, &script)).unwrap());
        assert!(!unused.exists());
    }
}

/// An Instance of an older ede: its folder with a lease that is locked until
/// it is dropped.
struct Older {
    folder: PathBuf,
    lease: File,
}

impl Older {
    const REFUSAL: &str = "Quit the older ede that is using this profile, then start ede again";

    fn start(options: &Options) -> Self {
        let folder = options.root.join("instances").join(format!("{:032x}", 7));
        fs::create_dir(&folder).unwrap();
        let lease = private_open(&folder.join("lease"), true).unwrap();
        assert!(try_lock(&lease).unwrap());
        Self { folder, lease }
    }
}

impl Drop for Older {
    fn drop(&mut self) {
        unlock(&self.lease);
    }
}

/// C11: an older ede with the profile open would lose its catalog, so ede
/// does not start beside it and writes nothing.
#[test]
fn a_start_beside_an_older_ede_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    drop(Registry::open(options.clone()).unwrap());
    let before = bytes(&options);
    let older = Older::start(&options);
    let format = older.folder.join("format");
    for marker in [None, Some("2\n"), Some("0\n"), Some("x\n"), Some("")] {
        if let Some(marker) = marker {
            let _ = fs::remove_file(&format);
            write!(private_open(&format, true).unwrap(), "{marker}").unwrap();
        }
        let refused = Registry::open(options.clone()).err().expect("refused");
        assert_eq!(refused.to_string(), Older::REFUSAL);
        assert!(bytes(&options) == before, "{marker:?}");
        assert_eq!(
            instances(&options),
            std::slice::from_ref(&older.folder),
            "{marker:?}"
        );
    }
    // One that reads the catalog of a running ede, this version or a later.
    for marker in ["3\n", "4\n"] {
        fs::remove_file(&format).unwrap();
        write!(private_open(&format, true).unwrap(), "{marker}").unwrap();
        drop(Registry::open(options.clone()).unwrap());
        assert_eq!(&bytes(&options)[..8], b"EDECAT03", "one is still running");
    }
    fs::remove_file(&format).unwrap();
    drop(older);
    drop(Registry::open(options.clone()).unwrap());
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
    assert!(instances(&options).is_empty());
}

/// C11: while the catalog could not be given its other form it is at rest, and
/// an older ede can start. From then on it stays at rest.
#[test]
fn a_catalog_at_rest_beside_an_older_ede_stays_so() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    drop(Registry::open(options.clone()).unwrap());
    let script = Arc::new(Script::default());
    script.refuse(IoPoint::Publish, 0, 1);
    let mut registry = Registry::open(with(&options, &script)).unwrap();
    assert!(script.is_over());
    let older = Older::start(&options);
    let before = bytes(&options);
    assert_eq!(&before[..8], b"EDECAT02");
    let error = transact(&mut registry, creation("Refused")).unwrap_err();
    assert_eq!(error.to_string(), Older::REFUSAL);
    assert_eq!(registry.pending(), None);
    // What the older one saves is read, and not given the other form either,
    // also when the disk has to be asked twice to keep it.
    for refused in [0, 1] {
        let mut image = Image::read(&catalog(&options)).unwrap();
        image.compact(&options, Form::AtRest).unwrap();
        script.refuse(IoPoint::JournalSync, 0, refused);
        assert_eq!(registry.page(None).unwrap().len(), 1);
        assert!(script.is_over());
        assert!(bytes(&options) == before);
    }
    drop(older);
    transact(&mut registry, creation("Kept")).unwrap();
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
}

/// A catalog at rest that appears while ede runs, from an Instance that took
/// itself for the last one, gets the form that older versions refuse.
#[test]
fn a_catalog_at_rest_is_taken_back_into_use() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    transact(&mut registry, creation("Work")).unwrap();
    let mut image = Image::read(&catalog(&options)).unwrap();
    image.compact(&options, Form::AtRest).unwrap();
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
    assert_eq!(names(&known(&registry).1), ["Work"]);
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
}

/// Whether an entry that cannot be checked is an Instance that runs is not
/// known, so nobody is the last one beside it. It does not stop a start.
#[test]
fn an_instance_that_cannot_be_checked_may_be_running() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let registry = Registry::open(options.clone()).unwrap();
    let folder = options.root.join("instances").join(format!("{:032x}", 7));
    fs::create_dir_all(folder.join("lease")).unwrap();
    drop(registry);
    assert_eq!(&bytes(&options)[..8], b"EDECAT03");
    let registry = Registry::open(options.clone()).unwrap();
    fs::remove_dir_all(folder).unwrap();
    drop(registry);
    assert_eq!(&bytes(&options)[..8], b"EDECAT02");
}

/// After a panic part way through a change nobody knows what the memory has,
/// so it is not written over the catalog. The folder goes as always.
#[test]
fn a_panic_leaves_the_catalog_as_it_is() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    transact(&mut registry, creation("Work")).unwrap();
    let before = bytes(&options);
    let panic = std::panic::AssertUnwindSafe(|| {
        let _catalog = registry.catalog.observe().unwrap();
        std::panic::resume_unwind(Box::new(()));
    });
    std::panic::catch_unwind(panic).unwrap_err();
    drop(registry);
    assert!(bytes(&options) == before);
    assert!(instances(&options).is_empty());
}

/// C7: a change adds to the catalog what it changes and no more, however many
/// Tabs there are, and other Instances read no more than that.
#[test]
fn a_change_appends_only_itself() {
    let directory = tempfile::tempdir().unwrap();
    let options = options(directory.path());
    let mut registry = Registry::open(options.clone()).unwrap();
    let other = Registry::open(options.clone()).unwrap();
    let session = registry.page(None).unwrap()[0].clone();
    for index in 0..50 {
        let path = format!("/files/{index}.txt");
        named(&mut registry, session.id, Path::new(&path));
    }
    known(&other);
    let (loads, seen) = (activity(&other).loads, activity(&other).followed.len());
    let before = bytes(&options);
    let tab = named(&mut registry, session.id, Path::new("/files/one more.txt"));
    let after = bytes(&options);
    assert!(after.starts_with(&before), "what was there stays");
    let mut changed = Vec::new();
    for record in [Record::Tab(tab), Record::Session(session)] {
        codec::write_record(&mut changed, record).unwrap();
    }
    // The receipt: its length, kind, two IDs and a generation.
    let receipt = 4 + 1 + 16 + 16 + 8;
    assert!(after.len() - before.len() <= changed.len() + receipt + 64);
    assert_eq!(known(&other), saved(&options));
    let Activity {
        loads: now,
        followed,
        ..
    } = activity(&other);
    assert_eq!((now, followed.len()), (loads, seen + 1));
}

/// C7: what a change costs with many Tabs, and what it costs another Instance
/// to follow. It prints the numbers, also those for one that starts.
///
/// Run it in a release build: `cargo test --release --lib -- --ignored
/// --nocapture changes_cost_the_same_with_many_tabs`.
#[test]
#[ignore = "a measurement: needs a release build"]
fn changes_cost_the_same_with_many_tabs() {
    let median = |times: &mut Vec<Duration>| {
        times.sort_unstable();
        times[times.len() / 2]
    };
    for (sessions, tabs) in [(1, 150), (1, 2_000), (5, 10_000)] {
        let lab = Lab::new();
        let options = &lab.options;
        for session in 0..sessions {
            let files = (0..tabs / sessions).map(many::file);
            many::add_session(options, &format!("Work {session}"), files);
        }
        let length = bytes(options).len();

        let start = Instant::now();
        let mut one = Registry::open(options.clone()).unwrap();
        let open = start.elapsed();
        let two = Registry::open(options.clone()).unwrap();
        let session = one.page(None).unwrap()[1].id;
        let before = activity(&one);
        let (mut changes, mut follows, mut idle) = (Vec::new(), Vec::new(), Vec::new());
        for index in 0..500 {
            let start = Instant::now();
            let path = format!("/more/{index}");
            let tab = named(&mut one, session, Path::new(&path));
            let remove = TabChange::Remove {
                at: TabAuthority::from(&tab),
                content: None,
                kept: Vec::new(),
            };
            transact(&mut one, Change::Tab(remove)).unwrap();
            changes.push(start.elapsed() / 2);
            let start = Instant::now();
            two.snapshot(None, Some(0)).unwrap();
            follows.push(start.elapsed());
            let start = Instant::now();
            let generation = two.catalog.observe().unwrap().generation();
            assert!(two.snapshot(None, Some(generation)).unwrap().is_none());
            idle.push(start.elapsed() / 2);
        }
        assert_eq!(activity(&one).loads, before.loads, "nothing is read again");
        let change = median(&mut changes);
        println!(
            "{tabs} Tabs, {length} bytes: start {open:?}, change {change:?}, follow two {:?}, \
             look {:?}, new files {}",
            median(&mut follows),
            median(&mut idle),
            activity(&one).compactions - before.compactions,
        );
        assert!(change < Duration::from_millis(20), "{change:?}");
    }
}
