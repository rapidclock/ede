//! Following a file on a server, which has to be asked for everything.
//!
//! A server gives no identity of a file. What tells whether a file is still the
//! one that was read is therefore the text itself: the last [`Witness`] bytes in
//! front of the place that ede has reached.

use super::follow::{GAP, ROTATED, Read, TRUNCATED, Witness, unavailable};
use crate::{
    document::{Cancellation, Error},
    ssh::{
        connections::Hold,
        files::{self, Attributes, Opened, Stop},
    },
};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// How often ede asks what there is of the file.
const INTERVAL: Duration = Duration::from_secs(1);
/// How much is read at once. The place in front of it is compared each time.
const ROUND: u64 = 1 << 20;
/// How often a file that got another name may still have grown, until ede goes
/// over to the new one.
const LATE: u8 = 5;
/// Why a file is read from its start after a drop: its path leads to another
/// text now.
const REPLACED: &str = "File replaced while not connected";

/// What is at the path now, which can be another file than the one that is
/// being read.
struct Next {
    file: Opened,
    /// How often the one that is being read has changed since.
    late: u8,
    /// Whether the two have to be compared, once that one is read to its end.
    is_doubted: bool,
    /// Whether this is what is read then.
    is_due: bool,
}

/// Follows a file on a server.
pub(super) struct Follower {
    hold: Hold,
    path: PathBuf,
    /// Nothing while there is no connection, or no file.
    file: Option<Opened>,
    /// Up to where the file was read, and what it was there.
    place: u64,
    witness: Witness,
    /// What the server said of the file last.
    seen: Attributes,
    /// Up to where there is something to read.
    end: u64,
    /// Whether the last look found a change.
    has_changed: bool,
    /// Whether the text at the place has to be compared.
    is_doubted: bool,
    /// What ede says when it finds another file at the path after it had none.
    gap: &'static str,
    next: Option<Next>,
    /// What was read, and how much of it was taken.
    read: Vec<u8>,
    taken: usize,
    look_at: Instant,
    interval: Duration,
    warning: Option<String>,
}

/// Whether the two can not be of one file that stood still.
fn differ(one: &Attributes, other: &Attributes) -> bool {
    one.size != other.size || one.owner != other.owner || changed_at(one) != changed_at(other)
}

/// When the file was changed last. What only reads it changes the other time.
fn changed_at(attributes: &Attributes) -> Option<u32> {
    attributes.times.map(|(_, changed)| changed)
}

fn size(attributes: &Attributes) -> Result<u64, files::Error> {
    let unknown = || files::Error::Refused("The server does not tell its size".into());
    attributes.size.ok_or_else(unknown)
}

/// Whether `file` has `witness` in front of `place`, which one that is shorter
/// has not.
fn continues(
    file: &Opened,
    place: u64,
    witness: &Witness,
    stop: Stop,
) -> Result<bool, files::Error> {
    let witness = witness.bytes();
    Ok(witness.is_empty() || file.read(place, 0, witness.len(), stop)?.1 == witness)
}

impl Follower {
    /// Follow the file at `path`. Without a connection it is opened later.
    pub(super) fn open(hold: Hold, path: PathBuf, cancel: &Cancellation) -> Result<Self, Error> {
        let mut follower = Self {
            hold,
            path,
            file: None,
            place: 0,
            witness: Witness::default(),
            seen: Attributes::default(),
            end: 0,
            has_changed: false,
            is_doubted: false,
            gap: REPLACED,
            next: None,
            read: Vec::new(),
            taken: 0,
            look_at: Instant::now(),
            interval: INTERVAL,
            warning: None,
        };
        let Some(files) = follower.hold.files() else {
            return Ok(follower);
        };
        let stop = || cancel.is_cancelled();
        match files.open(&follower.path, &stop) {
            Ok(file) => follower.begin(file),
            Err(files::Error::Gone) => {}
            Err(files::Error::Stopped) => return Err(Error::Cancelled),
            Err(error) => return Err(Error::Server(error.to_string())),
        }
        Ok(follower)
    }

    /// Where the path led to when the file was opened.
    pub(super) fn resolved(&self) -> Option<&Path> {
        self.file.as_ref().map(Opened::real)
    }

    /// Give what comes next, as much as `buffer` holds.
    pub(super) fn read(&mut self, buffer: &mut [u8], cancel: &Cancellation) -> Result<Read, Error> {
        if self.taken == self.read.len() {
            let had_file = self.file.is_some();
            match self.go_on(&|| cancel.is_cancelled()) {
                Ok(Some(reason)) => return Ok(Read::Seam(reason)),
                Ok(None) => {}
                Err(files::Error::Stopped) => return Err(Error::Cancelled),
                Err(files::Error::Gone) => {
                    // Without an open file, the reason was told already.
                    if had_file {
                        self.gap = REPLACED;
                    }
                    self.leave();
                    let name = &self.hold.server().name;
                    return Ok(Read::Away(format!("waiting for {name}")));
                }
                // Such as a file system of the server that went away.
                Err(error) => {
                    if had_file && self.file.is_none() {
                        self.gap = GAP;
                    }
                    self.next = None;
                    self.warning = Some(unavailable(&error));
                }
            }
        }
        let rest = &self.read[self.taken..];
        let count = rest.len().min(buffer.len());
        if count == 0 {
            return Ok(Read::Idle(self.warning.clone()));
        }
        buffer[..count].copy_from_slice(&rest[..count]);
        self.taken += count;
        Ok(Read::Bytes(count, self.warning.clone()))
    }

    /// Look and read as far as there is a reason to. The text is why what comes
    /// next is another file.
    fn go_on(&mut self, stop: Stop) -> Result<Option<&'static str>, files::Error> {
        let files = self.hold.files().ok_or(files::Error::Gone)?;
        // What the old one still gets once ede is about to leave it is not
        // looked for. It could go on growing.
        let is_leaving = self.next.as_ref().is_some_and(|next| next.is_due);
        let is_time = !is_leaving && Instant::now() >= self.look_at;
        if is_time {
            self.look_at = Instant::now() + self.interval;
        }
        // An error drops the file. It is opened anew then.
        let reason = match self.file.take() {
            Some(file) if is_time => self.look(&files, file, stop)?,
            None if is_time => self.open_again(&files, stop)?,
            file => {
                self.file = file;
                None
            }
        };
        let reason = match reason {
            None => self.read_on(stop)?,
            reason => reason,
        };
        if let Some(reason) = reason {
            // What is there now is read from its start. When the open file was
            // written anew, its text comes before that of the file that waits,
            // but not as often as somebody writes it anew.
            let mut next = self.next.take();
            let kept = next.take_if(|next| reason == TRUNCATED && next.late < LATE);
            if let Some(file) = next.map(|next| next.file).or_else(|| self.file.take()) {
                self.begin(file);
            }
            self.next = kept.map(|next| Next {
                late: next.late + 1,
                is_due: false,
                ..next
            });
        }
        Ok(reason)
    }

    /// Open what is at the path now, after there was no open file. The text is
    /// why it has to be read from its start.
    fn open_again(
        &mut self,
        files: &files::Files,
        stop: Stop,
    ) -> Result<Option<&'static str>, files::Error> {
        let file = files.open(&self.path, stop)?;
        let seen = file.attributes(stop)?;
        self.warning = None;
        let is_same = continues(&file, self.place, &self.witness, stop)?;
        self.go_over(file, seen);
        Ok((!is_same).then_some(self.gap))
    }

    /// Ask what there is of the open file and at its path. The text is why the
    /// file has to be read from its start.
    fn look(
        &mut self,
        files: &files::Files,
        file: Opened,
        stop: Stop,
    ) -> Result<Option<&'static str>, files::Error> {
        let (seen, there) = file.look(stop)?;
        let end = size(&seen)?;
        self.file = Some(file);
        if end < self.place {
            return Ok(Some(TRUNCATED));
        }
        let has_changed = differ(&seen, &self.seen);
        // The times of a server are in whole seconds: a change can come after
        // the look at a file and have the same time. So everything is compared
        // once more when it stands still.
        let is_still = self.has_changed && !has_changed;
        self.is_doubted |= has_changed || is_still;
        self.has_changed = has_changed;
        self.seen = seen;
        self.end = end;
        if let Some(next) = &mut self.next {
            // Whoever writes the file goes over to the new one a little later.
            next.late += u8::from(has_changed);
            next.is_doubted = true;
            next.is_due = !has_changed || next.late >= LATE;
            return Ok(None);
        }
        let there = match there {
            Err(error @ (files::Error::Gone | files::Error::Stopped)) => return Err(error),
            Err(error) => {
                self.warning = Some(unavailable(&error));
                return Ok(None);
            }
            Ok(there) => there,
        };
        self.warning = None;
        // On a file that is being written, the two differ now and then.
        if !differ(&seen, &there) && !is_still {
            return Ok(None);
        }
        // They are not compared yet. The open one can have text that ede has not
        // read, which would be lost with it. And of an empty one there is
        // nothing to compare.
        match files.open(&self.path, stop) {
            Err(error @ (files::Error::Gone | files::Error::Stopped)) => return Err(error),
            Err(error) => self.warning = Some(unavailable(&error)),
            Ok(file) => {
                self.next = Some(Next {
                    file,
                    late: 0,
                    is_doubted: false,
                    is_due: false,
                });
            }
        }
        Ok(None)
    }

    /// Read the next round. The text is why the file has to be read from its
    /// start.
    fn read_on(&mut self, stop: Stop) -> Result<Option<&'static str>, files::Error> {
        // An error drops this one, too.
        let Some(file) = self.file.take() else {
            return Ok(None);
        };
        let length = (self.end - self.place).min(ROUND);
        let is_read = length == 0 && !self.is_doubted;
        let mut is_same = true;
        if !is_read {
            let before = self.witness.bytes();
            let (data, witness) = file.read(self.place, length as usize, before.len(), stop)?;
            is_same = witness == before;
            if is_same {
                self.is_doubted = false;
                if data.is_empty() {
                    // It has become shorter. The next look tells more.
                    self.end = self.place;
                }
                self.place += data.len() as u64;
                self.witness.add(&data);
                self.read = data;
                self.taken = 0;
            }
        }
        self.file = Some(file);
        if !is_same {
            return Ok(Some(TRUNCATED));
        }
        if !is_read {
            return Ok(None);
        }
        // Now the open one has nothing that the other one would not have, if
        // they are the same.
        // Of an empty one nothing can be compared. When it was made empty, what is
        // written to it now can take a moment.
        let is_time = |next: &mut Next| next.is_doubted && (self.place > 0 || next.is_due);
        let Some(mut next) = self.next.take_if(is_time) else {
            return Ok(None);
        };
        let seen = next.file.attributes(stop)?;
        if continues(&next.file, self.place, &self.witness, stop)? {
            self.go_over(next.file, seen);
            return Ok(None);
        }
        let is_due = next.is_due;
        next.is_doubted = is_due;
        self.next = Some(next);
        Ok(is_due.then_some(ROTATED))
    }

    /// Read `file` from its start.
    fn begin(&mut self, file: Opened) {
        self.file = Some(file);
        self.place = 0;
        self.witness.clear();
        self.seen = Attributes::default();
        self.end = 0;
        self.has_changed = false;
        self.is_doubted = false;
        self.next = None;
        self.look_at = Instant::now();
    }

    /// Go on in `file`, which has what was read so far.
    fn go_over(&mut self, file: Opened, seen: Attributes) {
        // It can have been written after it was asked for its size.
        self.end = seen.size.unwrap_or(0).max(self.place);
        self.file = Some(file);
        self.seen = seen;
        self.next = None;
    }

    /// The connection to the server is gone, and the open files with it.
    fn leave(&mut self) {
        self.file = None;
        self.next = None;
        self.look_at = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    //! Files of a real server, which this computer is, too.

    use super::*;
    use crate::{
        ssh::{
            address::{Kind, Server},
            connections::Connections,
            files::{Step, tests::Remote},
            test_server::config,
        },
        test_support::deadline,
    };
    use std::{
        fs::{self, File},
        io::Write,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
    };

    /// A follower of `app.log`, and what it gave until now.
    struct Log {
        follower: Follower,
        text: Vec<u8>,
        reasons: Vec<&'static str>,
        /// What it said last beside text.
        said: Option<Read>,
        connections: Connections,
        remote: Remote,
    }

    impl Log {
        /// Follow a file with this text.
        fn new(text: &[u8]) -> Option<Self> {
            let remote = Remote::new()?;
            let path = remote.write("app.log", text);
            let connections = Connections::new(remote.ssh.clone());
            let known = remote.fixture.home.join("known");
            connections.configure(&config([remote.server.target("web1", &known)]));
            let hold = connections.hold(&Server::picked("web1", Kind::Target));
            hold.logged_in();
            let mut follower = Follower::open(hold, path, &Cancellation::default()).unwrap();
            follower.interval = Duration::from_millis(20);
            Some(Self {
                follower,
                text: Vec::new(),
                reasons: Vec::new(),
                said: None,
                connections,
                remote,
            })
        }

        fn files(&self) -> files::Files {
            self.follower.hold.files().unwrap()
        }

        /// Read once.
        fn read(&mut self) {
            let mut buffer = [0; 64 << 10];
            let read = self.follower.read(&mut buffer, &Cancellation::default());
            self.said = Some(match read.unwrap() {
                Read::Bytes(count, warning) => {
                    self.text.extend_from_slice(&buffer[..count]);
                    Read::Bytes(count, warning)
                }
                Read::Seam(reason) => {
                    self.reasons.push(reason);
                    Read::Seam(reason)
                }
                other => other,
            });
        }

        #[track_caller]
        fn until(&mut self, what: &str, is_done: impl Fn(&Self) -> bool) {
            let until = deadline();
            while !is_done(self) {
                let text =
                    String::from_utf8_lossy(&self.text[self.text.len().saturating_sub(200)..]);
                assert!(
                    Instant::now() < until,
                    "{what}: {:?} {:?} {text:?}",
                    self.reasons,
                    self.said
                );
                self.connections.poll();
                self.read();
                if !matches!(self.said, Some(Read::Bytes(..))) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }

        /// Wait until all of this has come, and then nothing for some looks.
        #[track_caller]
        fn gives(&mut self, text: &str) {
            self.until(text, |log| log.text.len() >= text.len());
            assert_eq!(String::from_utf8_lossy(&self.text), text);
            let end = Instant::now() + Duration::from_millis(150);
            while Instant::now() < end {
                self.read();
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(String::from_utf8_lossy(&self.text), text);
        }

        fn append(&self, text: &str) {
            append(&self.remote.path("app.log"), text);
        }

        /// The network is gone.
        #[track_caller]
        fn lose(&mut self) {
            self.remote.server.go();
            self.until("not lost", |log| log.said == Some(waits()));
        }

        #[track_caller]
        fn come_back(&mut self) {
            self.remote.server.come_back();
            let hold = self.follower.hold.clone();
            self.connections.until("not back", || {
                use crate::ssh::connections::{Away, State};
                match hold.state() {
                    State::Away(Away::Reconnecting {
                        next: Some(next), ..
                    }) => {
                        self.connections.pass(next);
                        None
                    }
                    State::LoggedIn(..) => Some(()),
                    _ => None,
                }
            });
        }
    }

    fn waits() -> Read {
        Read::Away("waiting for web1".into())
    }

    fn append(path: &Path, text: &str) {
        let mut file = File::options().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    }

    /// C11: a file is followed from its start, and then as it grows.
    #[test]
    fn a_growing_file_is_followed() {
        let line = "a line of 64 bytes, as they are in the log of a service ......\n";
        let all = line.repeat((64 << 20) / line.len());
        let Some(mut log) = Log::new(all.as_bytes()) else {
            return;
        };
        log.until("the start", |log| log.text.len() >= all.len());
        assert!(log.text == all.as_bytes());
        assert_eq!(log.follower.resolved(), Some(&*log.remote.path("app.log")));
        for number in 0..5 {
            log.text.clear();
            let text = format!("line {number}\nand a part of the next");
            log.append(&text);
            log.gives(&text);
        }
        assert_eq!(log.reasons, [""; 0]);
        assert_eq!(log.said, Some(Read::Idle(None)));

        // Whoever does not want it any more does not wait for a server.
        log.remote.server.freeze();
        let cancel = Cancellation::default();
        let stops = cancel.clone();
        let stop = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            stops.cancel();
        });
        let end = loop {
            match log.follower.read(&mut [0; 10], &cancel) {
                Ok(Read::Idle(None)) => {}
                end => break end,
            }
        };
        assert!(matches!(end, Err(Error::Cancelled)), "{end:?}");
        stop.join().unwrap();
    }

    /// C12: every way to put another text there is noticed, and nothing of the
    /// old file's end is lost when it got another name.
    #[test]
    fn a_new_file_is_followed_from_its_start() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        let (path, old) = (log.remote.path("app.log"), log.remote.path("app.log.1"));
        log.gives("one\n");

        // Whoever writes goes on in the old file for a while.
        log.append("two\n");
        fs::rename(&path, &old).unwrap();
        append(&old, "three\n");
        log.until("no warning", |log| {
            matches!(&log.said, Some(Read::Idle(Some(text)))
                if text == "Follow path unavailable: No such file")
        });
        log.remote.write("app.log", b"new\n");
        log.until("no other file", |log| log.follower.next.is_some());
        append(&old, "four\n");
        log.gives("one\ntwo\nthree\nfour\nnew\n");
        assert_eq!(log.reasons, [ROTATED]);
        assert_eq!(log.said, Some(Read::Idle(None)));

        // Emptied, and then written to.
        File::options()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        log.until("not cut short", |log| log.reasons.len() == 2);
        log.text.clear();
        log.append("a\n");
        log.gives("a\n");
        // Both between two looks, so that it is longer than before.
        fs::write(&path, "b\nand more\n").unwrap();
        log.text.clear();
        log.gives("b\nand more\n");
        // Of the same length, and in the second in which ede last looked.
        log.follower.interval = INTERVAL;
        fs::write(&path, "c\nand still more\n").unwrap();
        log.text.clear();
        log.until("not c", |log| log.text == b"c\nand still more\n");
        let changed = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, "d\nand still more\n").unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(changed).unwrap();
        log.text.clear();
        log.until("not d", |log| log.text == b"d\nand still more\n");
        log.follower.interval = Duration::from_millis(20);
        log.gives("d\nand still more\n");
        assert_eq!(log.reasons[1..], [TRUNCATED; 4]);

        fs::remove_file(&path).unwrap();
        log.remote
            .write("app.log", b"e\nis a file that is longer\n");
        log.text.clear();
        log.gives("e\nis a file that is longer\n");
        assert_eq!(log.reasons[5..], [ROTATED]);
        // A link that leads to another file now.
        fs::remove_file(&path).unwrap();
        let second = log.remote.write("second.log", b"f\n");
        std::os::unix::fs::symlink(&second, &path).unwrap();
        log.text.clear();
        log.gives("f\n");
        assert_eq!(log.follower.resolved(), Some(&*second));
        // A folder is not followed, and what was there stays open.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        append(&second, "g\n");
        log.gives("f\ng\n");
        let warning = "Follow path unavailable: Not a regular file";
        assert_eq!(log.said, Some(Read::Idle(Some(warning.into()))));
    }

    /// Reads until there was nothing more for some looks.
    fn all_of(log: &mut Log) -> String {
        let end = Instant::now() + Duration::from_millis(400);
        while Instant::now() < end {
            log.connections.poll();
            log.read();
            thread::sleep(Duration::from_millis(1));
        }
        String::from_utf8_lossy(&log.text).into_owned()
    }

    /// What comes between two looks: the file gets more, and another one takes
    /// its place. Nothing of the first is lost, however little ede knew of it.
    #[test]
    fn what_a_file_got_before_it_was_replaced_is_read() {
        let head = "time,level,text\n";
        for (known, more, new) in [
            ("", "old 1\nold 2\n", "new\n"),
            (head, "1,old\n", "time,level,text\n2,newer\n"),
            (head, "1,old\n", head),
        ] {
            let Some(mut log) = Log::new(known.as_bytes()) else {
                return;
            };
            assert_eq!(all_of(&mut log), known);
            log.follower.look_at += Duration::from_secs(1000);
            let (path, old) = (log.remote.path("app.log"), log.remote.path("app.log.1"));
            log.append(more);
            fs::rename(&path, &old).unwrap();
            log.remote.write("app.log", new.as_bytes());
            log.follower.look_at = Instant::now();
            assert_eq!(all_of(&mut log), [known, more, new].concat());
            assert_eq!(log.reasons, [ROTATED], "{known:?}");
        }
    }

    /// The new file has its turn, too, when the next one is there before ede has
    /// left the old one.
    #[test]
    fn a_file_between_two_others_is_read() {
        let Some(mut log) = Log::new(b"a\n") else {
            return;
        };
        assert_eq!(all_of(&mut log), "a\n");
        let path = log.remote.path("app.log");
        fs::rename(&path, log.remote.path("app.log.1")).unwrap();
        log.remote.write("app.log", b"b 1\n");
        log.until("no next", |log| log.follower.next.is_some());
        log.append("b 2\n");
        fs::rename(&path, log.remote.path("app.log.2")).unwrap();
        log.remote.write("app.log", b"c\n");
        assert_eq!(all_of(&mut log), "a\nb 1\nb 2\nc\n");
        assert_eq!(log.reasons, [ROTATED; 2]);
    }

    /// The server tells whole seconds. A file of the same length can take the
    /// place in the second in which ede has looked.
    #[test]
    fn a_new_file_with_the_same_length_and_time_is_noticed() {
        let Some(mut log) = Log::new(b"state: one\n") else {
            return;
        };
        log.follower.interval = INTERVAL;
        log.until("not read", |log| log.text == b"state: one\n");
        let path = log.remote.path("app.log");
        let changed = fs::metadata(&path).unwrap().modified().unwrap();
        let new = log.remote.write("new", b"state: two\n");
        let file = File::options().write(true).open(&new).unwrap();
        file.set_modified(changed).unwrap();
        fs::rename(&new, &path).unwrap();
        log.until("not noticed", |log| log.text == b"state: one\nstate: two\n");
        assert_eq!(log.reasons, [ROTATED]);
    }

    /// Whoever never goes over to the new file does not hold ede at the old one.
    #[test]
    fn a_new_file_is_followed_after_a_while() {
        let Some(mut log) = Log::new(b"old\n") else {
            return;
        };
        log.gives("old\n");
        let (path, old) = (log.remote.path("app.log"), log.remote.path("app.log.1"));
        fs::rename(&path, &old).unwrap();
        log.remote.write("app.log", b"new\n");
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = looks.clone();
        log.files().at_each_step(move |step| {
            counted.fetch_add(usize::from(step == Step::LookAgain), Ordering::AcqRel);
            Ok(())
        });
        // There is a look at each round, and it finds more than the one before.
        log.follower.interval = Duration::ZERO;
        let until = deadline();
        while log.reasons.is_empty() {
            assert!(Instant::now() < until, "still at the old one");
            append(&old, "more\n");
            log.read();
        }
        assert_eq!(log.reasons, [ROTATED]);
        let looks = looks.load(Ordering::Acquire);
        assert_eq!(looks, 1 + usize::from(LATE), "looks at the old one");
        log.until("not the new one", |log| log.text.ends_with(b"more\nnew\n"));
    }

    /// C12: a file that is being written differs from one question to the next,
    /// and stays the same file.
    #[test]
    fn a_busy_file_is_one_file() {
        let Some(mut log) = Log::new(b"") else { return };
        log.follower.interval = Duration::from_millis(1);
        let path = log.remote.path("app.log");
        let looks = Arc::new(AtomicUsize::new(0));
        let is_over = Arc::new(AtomicBool::new(false));
        let hook = {
            let (path, looks, is_over) = (path.clone(), looks.clone(), is_over.clone());
            move |step| {
                // Between the question about the open file and the one about the
                // path. It holds up the first long enough to be answered.
                if step == Step::LookAgain && !is_over.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                    append(&path, "from a look\n");
                    looks.fetch_add(1, Ordering::AcqRel);
                }
                Ok(())
            }
        };
        log.files().at_each_step(hook);
        let writer = thread::spawn({
            let (path, is_over) = (path.clone(), is_over.clone());
            move || {
                let mut file = File::options().append(true).open(path).unwrap();
                for number in 0.. {
                    if is_over.load(Ordering::Acquire) {
                        break;
                    }
                    writeln!(file, "line {number}").unwrap();
                    thread::sleep(Duration::from_millis(1));
                }
            }
        });
        log.until("too few looks", |_| looks.load(Ordering::Acquire) >= 300);
        is_over.store(true, Ordering::Release);
        writer.join().unwrap();
        let all = fs::read(&path).unwrap();
        log.until("not all of it", |log| log.text.len() >= all.len());
        assert!(log.text == all);
        assert_eq!(log.reasons, [""; 0]);
    }

    /// C13: a follower goes on where it was after the connection comes back.
    #[test]
    fn a_dropped_connection_loses_no_line() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        log.gives("one\n");
        log.lose();
        log.append("two\n");
        log.come_back();
        log.gives("one\ntwo\n");
        assert_eq!(log.reasons, [""; 0]);

        // Another file is there meanwhile, longer than what was read.
        log.lose();
        let (path, old) = (log.remote.path("app.log"), log.remote.path("app.log.1"));
        fs::rename(&path, &old).unwrap();
        log.remote.write("app.log", b"three is a longer line\n");
        log.come_back();
        log.gives("one\ntwo\nthree is a longer line\n");
        assert_eq!(log.reasons, [REPLACED]);

        // A shorter one, that is not there at once.
        log.lose();
        fs::remove_file(&path).unwrap();
        log.come_back();
        let missing = "Follow path unavailable: No such file";
        log.until("no warning", |log| {
            log.said == Some(Read::Idle(Some(missing.into())))
        });
        log.lose();
        log.come_back();
        log.remote.write("app.log", b"4\n");
        log.text.clear();
        log.gives("4\n");
        assert_eq!(log.reasons, [REPLACED; 2]);

        // Cut in the middle of everything that is asked.
        let step = Arc::new(AtomicUsize::new(0));
        let text = "a line of many\n".repeat(200_000);
        fs::write(&path, &text).unwrap();
        log.until("not cut short", |log| log.reasons.len() == 3);
        log.text.clear();
        for cut in 0..12 {
            step.store(0, Ordering::Release);
            let (step, files) = (step.clone(), log.files());
            log.files().at_each_step(move |_| {
                if step.fetch_add(1, Ordering::AcqRel) == cut {
                    files.cut();
                }
                Ok(())
            });
            log.until("not cut", |log| log.said == Some(waits()));
            log.come_back();
        }
        log.until("not all of it", |log| log.text.len() >= text.len());
        assert!(log.text == text.as_bytes());
        assert_eq!(log.reasons[2..], [TRUNCATED]);
    }

    /// An error of the server that was long ago says nothing about a drop, which
    /// can come in the middle of a request.
    #[test]
    fn a_drop_is_told_from_an_older_error() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        log.gives("one\n");
        let looks = AtomicUsize::new(0);
        log.files().at_each_step(move |step| {
            match step == Step::LookAgain && looks.fetch_add(1, Ordering::AcqRel) == 0 {
                true => Err(files::Error::Refused("Failure".into())),
                false => Ok(()),
            }
        });
        log.until("no error", |log| {
            matches!(log.said, Some(Read::Idle(Some(_))))
        });
        log.append("two\n");
        log.gives("one\ntwo\n");
        let files = log.files();
        log.files().at_each_step(move |step| {
            if step == Step::LookAgain {
                files.cut();
            }
            Ok(())
        });
        log.until("not lost", |log| log.said == Some(waits()));
        fs::remove_file(log.remote.path("app.log")).unwrap();
        log.remote.write("app.log", b"a new file\n");
        log.come_back();
        log.gives("one\ntwo\na new file\n");
        assert_eq!(log.reasons, [REPLACED]);
    }

    /// The file is written between the question for its size and the comparison.
    #[test]
    fn a_file_that_grows_while_it_is_compared_is_the_same() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        log.gives("one\n");
        log.lose();
        let path = log.remote.path("app.log");
        fs::write(&path, "").unwrap();
        log.come_back();
        log.files().at_each_step(move |step| {
            if step == Step::Read {
                fs::write(&path, "one\ntwo\n").unwrap();
            }
            Ok(())
        });
        log.gives("one\ntwo\n");
        assert_eq!(log.reasons, [""; 0]);
    }

    /// What can not be followed is said at once, and without a connection it is
    /// tried later.
    #[test]
    fn a_file_that_does_not_open_is_not_followed() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        let hold = log.follower.hold.clone();
        for (name, reason) in [("none.log", "No such file"), ("", "Not a regular file")] {
            let path = log.remote.path(name);
            let opened = Follower::open(hold.clone(), path, &Cancellation::default());
            assert_eq!(opened.err().unwrap().to_string(), reason);
        }
        log.lose();
        let path = log.remote.path("app.log");
        log.follower = Follower::open(hold, path, &Cancellation::default()).unwrap();
        log.text.clear();
        log.read();
        assert_eq!(log.said, Some(waits()));
        log.come_back();
        log.gives("one\n");
        assert_eq!(log.reasons, [""; 0]);
    }

    #[test]
    fn a_file_written_anew_and_then_replaced_is_read_before_the_next() {
        let Some(mut log) = Log::new(b"one\n") else {
            return;
        };
        log.gives("one\n");
        // Both happen between two looks.
        log.follower.look_at += Duration::from_secs(1000);
        let path = log.remote.path("app.log");
        fs::write(&path, "two, and more than before\n").unwrap();
        fs::rename(&path, log.remote.path("app.log.1")).unwrap();
        log.remote.write("app.log", b"three\n");
        log.follower.look_at = Instant::now();
        log.gives("one\ntwo, and more than before\nthree\n");
        assert_eq!(log.reasons, [TRUNCATED, ROTATED]);
    }

    /// The file that waits is not lost when the open one is written anew, also
    /// when it has another name by then.
    #[test]
    fn a_file_that_waits_stays_when_the_open_one_is_written_anew() {
        for (anew, expected, reasons) in [
            ("", "a\nb 1\nb 2\nc\n", &[TRUNCATED, ROTATED][..]),
            (
                "anew\n",
                "a\nanew\nb 1\nb 2\nc\n",
                &[TRUNCATED, ROTATED, ROTATED],
            ),
        ] {
            let Some(mut log) = Log::new(b"a\n") else {
                return;
            };
            log.gives("a\n");
            let [path, first, second] =
                ["app.log", "app.log.1", "app.log.2"].map(|name| log.remote.path(name));
            let far = Duration::from_secs(1000);
            fs::rename(&path, &first).unwrap();
            log.remote.write("app.log", b"b 1\n");
            // One look finds it.
            log.follower.interval = far;
            log.follower.look_at = Instant::now();
            log.until("no other file", |log| log.follower.next.is_some());
            append(&path, "b 2\n");
            fs::rename(&path, second).unwrap();
            log.remote.write("app.log", b"c\n");
            fs::write(first, anew).unwrap();
            log.follower.interval = Duration::from_millis(20);
            log.follower.look_at = Instant::now();
            log.gives(expected);
            assert_eq!(log.reasons, reasons, "{anew}");
        }
    }

    /// As a shell does with `>`, which makes the file empty before the program
    /// has something to say.
    #[test]
    fn a_file_that_is_empty_for_a_moment_is_read_before_the_next() {
        let Some(mut log) = Log::new(b"old 1\n") else {
            return;
        };
        log.gives("old 1\n");
        let old = log.remote.path("app.log.1");
        fs::rename(log.remote.path("app.log"), &old).unwrap();
        log.remote.write("app.log", b"new\n");
        log.follower.interval = Duration::from_secs(1000);
        log.follower.look_at = Instant::now();
        log.until("no other file", |log| log.follower.next.is_some());
        fs::write(&old, "").unwrap();
        log.follower.look_at = Instant::now();
        log.until("not empty", |log| log.reasons == [TRUNCATED]);
        // And the look that follows at once.
        for _ in 0..20 {
            log.read();
        }
        fs::write(&old, "old 2\n").unwrap();
        log.follower.interval = Duration::from_millis(20);
        log.follower.look_at = Instant::now();
        log.gives("old 1\nold 2\nnew\n");
        assert_eq!(log.reasons, [TRUNCATED, ROTATED]);
    }

    /// As where a link leads to the file of the next job, while the one before
    /// still writes how far it is.
    #[test]
    fn a_file_that_is_written_anew_for_ever_is_left() {
        let Some(mut log) = Log::new(b"job 1: 0\n") else {
            return;
        };
        log.gives("job 1: 0\n");
        let old = log.remote.path("app.log.1");
        fs::rename(log.remote.path("app.log"), &old).unwrap();
        log.remote.write("app.log", b"job 2\n");
        let (mut at, end) = (0, deadline());
        while !log.text.ends_with(b"job 2\n") {
            assert!(Instant::now() < end, "{:?}", log.reasons);
            at += 1;
            // Of another length each time, so that every look sees it.
            fs::write(&old, format!("job 1: {}\n", "x".repeat(at % 7))).unwrap();
            log.follower.look_at = Instant::now();
            log.read();
        }
        assert!(
            log.reasons.len() <= usize::from(LATE) + 1,
            "{:?}",
            log.reasons
        );
        assert_eq!(log.reasons.last(), Some(&ROTATED));
    }
}
