//! The one place that holds what the user types for `ssh`: passwords, key
//! passphrases and one-time codes.
//!
//! A [`Vault`] is one small area of memory that is kept out of swap and out of
//! crash dumps. A [`Secret`] is a text in it. The text being typed is in the
//! area from its first character, also while a key waits for ede to look at it,
//! and goes from there straight into the socket of the helper that `ssh` waits
//! for. What is given back or dropped is
//! overwritten with zeros.
//!
//! The vault also remembers passwords until ede closes, when the user wants
//! it. They are never written to a file. They are not encrypted, because the
//! key would lie beside them.

use nix::{
    libc::c_void,
    sys::mman::{MapFlags, ProtFlags, mlock, mmap_anonymous, munmap},
};
use std::{
    fmt,
    num::NonZeroUsize,
    ptr::{NonNull, write_volatile},
    slice,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{Ordering, compiler_fence},
    },
    time::Duration,
};
use unicode_segmentation::UnicodeSegmentation;

/// The longest answer, in bytes. `ssh` reads one into 1,024 bytes and needs the last of
/// them itself, so it would use a longer one without its end.
pub(crate) const BYTES: usize = 1023;
/// How many answers the area can hold.
const SLOTS: usize = 16;
/// How many of them can be remembered. The others are for the answer that is
/// being typed and for those that no server has accepted yet.
const REMEMBERED: usize = 12;
/// How many typed characters can wait behind the answers.
const KEYS: usize = BYTES / 4;
/// How long the user has to pause after a question that closed by itself. Until then
/// they can be typing the rest of the answer. They may look at the keyboard, and look
/// for a key there.
pub(crate) const PAUSE: Duration = Duration::from_secs(1);
const AREA: NonZeroUsize = NonZeroUsize::new((SLOTS + 1) * BYTES).expect("a size");

/// A target as ede knows it. An ede target and a host of the ssh config can
/// have the same name and are not the same.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Owner {
    /// The name that `ssh` is given.
    pub name: String,
    /// Whether it is a target in ede's settings.
    pub is_target: bool,
}

/// What a remembered answer belongs to. It is given for nothing else.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Key {
    pub owner: Owner,
    /// The user, the host name and the port that `ssh -G` reports.
    pub server: [String; 3],
    /// The question of `ssh`, as it came.
    pub question: String,
}

/// The locked memory of an Instance, created when it is first needed. Clones
/// share it.
#[derive(Clone)]
pub(crate) struct Vault(Arc<Mutex<State>>);

struct State {
    area: Option<Area>,
    /// The remembered answers by slot, the oldest first.
    remembered: Vec<(Key, usize)>,
    /// Set when ede ends: everything was wiped, and nothing comes in any more.
    closed: bool,
    /// The number of the newest [`Typing`], while there is one, and how many there
    /// have been.
    typing: Option<u64>,
    count: u64,
    /// The last question that closed while the user could be typing the answer.
    left: Option<Left>,
    /// The user has gone to another window, as far as the terminal tells.
    is_away: bool,
    system: System,
}

/// A closed question, and what is left of [`PAUSE`] until something that comes from the
/// terminal is not for it any more.
struct Left {
    question: u64,
    for_keys: Duration,
    /// The user can be fetching the answer from another window. So the time there is no
    /// pause for a paste.
    for_pastes: Duration,
}

/// What the vault asks of the system.
#[derive(Clone, Copy)]
struct System {
    /// Keep the area out of swap. False when the system does not allow it.
    lock: fn(NonNull<c_void>, usize) -> bool,
    /// Keep other programs, and crash dumps, away from this process.
    hide: fn(),
}

/// Anonymous memory for [`SLOTS`] texts and [`KEYS`] characters.
struct Area {
    start: NonNull<u8>,
    /// How many bytes of each slot are in use. `None` for a free slot.
    lengths: [Option<usize>; SLOTS],
    /// Which place has the oldest character that waits, and how many wait.
    keys: (usize, usize),
    is_locked: bool,
}

// SAFETY: the area is ordinary memory that belongs to this value alone.
unsafe impl Send for Area {}

impl Default for Vault {
    fn default() -> Self {
        Self::with(System { lock, hide })
    }
}

impl fmt::Debug for Vault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Vault").finish_non_exhaustive()
    }
}

/// Keep the memory out of swap.
fn lock(start: NonNull<c_void>, length: usize) -> bool {
    // SAFETY: the caller owns this memory. Locking changes nothing in it.
    unsafe { mlock(start, length) }.is_ok()
}

/// Turn off crash dumps of this process. On Linux this also stops other
/// programs of the same user from reading its memory, and holds for ede alone.
/// Elsewhere the programs that ede starts afterwards leave no dumps either.
pub(crate) fn hide() {
    #[cfg(target_os = "linux")]
    let _ = nix::sys::prctl::set_dumpable(false);
    #[cfg(not(target_os = "linux"))]
    let _ = nix::sys::resource::setrlimit(nix::sys::resource::Resource::RLIMIT_CORE, 0, 0);
}

/// Keep the area out of crash dumps, and out of the copy of ede that every
/// program starts as.
#[cfg(target_os = "linux")]
fn keep_to_ede(area: NonNull<c_void>) {
    use nix::sys::mman::{MmapAdvise, madvise};
    for advice in [MmapAdvise::MADV_DONTDUMP, MmapAdvise::MADV_DONTFORK] {
        // SAFETY: the memory was just made and has this size. The advice
        // changes nothing in it.
        let _ = unsafe { madvise(area, AREA.get(), advice) };
    }
}

/// Keep the area out of the copy of ede that every program starts as. There
/// are no crash dumps, see [`hide`].
#[cfg(target_os = "macos")]
fn keep_to_ede(area: NonNull<c_void>) {
    use nix::libc::{VM_INHERIT_NONE, minherit};
    // SAFETY: the memory was just made and has this size. This changes nothing
    // in it.
    let _ = unsafe { minherit(area.as_ptr(), AREA.get(), VM_INHERIT_NONE) };
}

/// Overwrite `bytes` with zeros in a way that the compiler does not leave out.
pub(crate) fn wipe(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: a reference is valid for writes.
        unsafe { write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

impl Area {
    fn new(system: System) -> Option<Self> {
        // SAFETY: new memory at a place that the system chooses.
        let start = unsafe {
            mmap_anonymous(
                None,
                AREA,
                ProtFlags::PROT_READ | ProtFlags::PROT_WRITE,
                MapFlags::MAP_PRIVATE,
            )
        }
        .ok()?;
        keep_to_ede(start);
        Some(Self {
            start: start.cast(),
            lengths: [None; SLOTS],
            keys: (0, 0),
            is_locked: (system.lock)(start, AREA.get()),
        })
    }

    fn all(&mut self) -> &mut [u8] {
        // SAFETY: the memory is this value's own, has this size, and holds
        // zeros at first.
        unsafe { slice::from_raw_parts_mut(self.start.as_ptr(), AREA.get()) }
    }

    fn slot(&mut self, slot: usize) -> &mut [u8] {
        &mut self.all()[slot * BYTES..][..BYTES]
    }

    /// The place of a character that waits.
    fn key(&mut self, at: usize) -> &mut [u8] {
        &mut self.all()[SLOTS * BYTES + at % KEYS * 4..][..4]
    }

    fn free(&mut self, slot: usize) {
        wipe(self.slot(slot));
        self.lengths[slot] = None;
    }

    fn count_free(&self) -> usize {
        self.lengths.iter().filter(|slot| slot.is_none()).count()
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        wipe(self.all());
        // SAFETY: nothing refers to the memory any more.
        let _ = unsafe { munmap(self.start.cast(), AREA.get()) };
    }
}

impl Left {
    fn new(question: u64) -> Self {
        Self {
            question,
            for_keys: PAUSE,
            for_pastes: PAUSE,
        }
    }
}

impl State {
    fn text(&mut self, slot: usize) -> &str {
        let Some(area) = &mut self.area else {
            return "";
        };
        let length = area.lengths[slot].unwrap_or_default();
        // Only whole characters are put in and taken out.
        std::str::from_utf8(&area.slot(slot)[..length]).unwrap_or_default()
    }

    fn free(&mut self, slot: usize) {
        if let Some(area) = &mut self.area {
            area.free(slot);
        }
    }

    fn forget(&mut self, matches: impl Fn(&Key) -> bool) {
        let mut slots = Vec::new();
        self.remembered.retain(|(key, slot)| {
            let is_kept = !matches(key);
            if !is_kept {
                slots.push(*slot);
            }
            is_kept
        });
        for slot in slots {
            self.free(slot);
        }
    }
}

impl Vault {
    fn with(system: System) -> Self {
        Self(Arc::new(Mutex::new(State {
            area: None,
            remembered: Vec::new(),
            closed: false,
            typing: None,
            count: 0,
            left: None,
            is_away: false,
            system,
        })))
    }

    /// A vault for tests. The test program itself stays as it is.
    #[cfg(test)]
    pub(crate) fn for_tests(can_lock: bool) -> Self {
        Self::with(System {
            lock: if can_lock { |_, _| true } else { |_, _| false },
            hide: || {},
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    /// An empty text to type into. `None` when the system gives no memory,
    /// when ede ends, or when 16 answers are on their way.
    pub(crate) fn secret(&self) -> Option<Secret> {
        let mut state = self.state();
        if state.closed {
            return None;
        }
        if state.area.is_none() {
            state.area = Area::new(state.system);
        }
        let area = state.area.as_mut()?;
        let slot = area.lengths.iter().position(Option::is_none)?;
        area.lengths[slot] = Some(0);
        drop(state);
        Some(Secret {
            vault: self.clone(),
            slot,
        })
    }

    /// Whether an answer can be remembered: the area is out of swap. Known
    /// once there was a [`Secret`].
    pub(crate) fn can_remember(&self) -> bool {
        self.state()
            .area
            .as_ref()
            .is_some_and(|area| area.is_locked)
    }

    /// Whether an answer that was given can be held until it is known to be
    /// right. Two slots always stay free: for the next question, and for what
    /// is pasted into it.
    pub(crate) fn has_room(&self) -> bool {
        self.state()
            .area
            .as_ref()
            .is_some_and(|area| area.count_free() >= 2)
    }

    /// Say that a question is open now, until the result is dropped or the next one
    /// is.
    pub(crate) fn typing(&self) -> Typing {
        let mut state = self.state();
        state.count += 1;
        state.typing = Some(state.count);
        Typing {
            question: state.count,
            vault: self.clone(),
        }
    }

    /// The number of the question that is open.
    pub(crate) fn open_question(&self) -> Option<u64> {
        self.state().typing
    }

    /// The number of the question that a key is for which comes from the terminal now.
    /// After [`Typing::leave`] that is the closed one until the user has paused, whatever
    /// is open by then. With another question over the text nobody goes on with that, so
    /// the time in another window is no pause then, as for a paste.
    pub(crate) fn question(&self) -> Option<u64> {
        self.question_while(|left, is_asked| {
            if is_asked {
                left.for_pastes
            } else {
                left.for_keys
            }
        })
    }

    /// The same for a paste. The reader of the terminal keeps one that is for a question
    /// out of files.
    pub(crate) fn question_of_paste(&self) -> Option<u64> {
        self.question_while(|left, _| left.for_pastes)
    }

    /// `rest` says how much of the pause is left. It gets whether a question is open.
    fn question_while(&self, rest: impl FnOnce(&Left, bool) -> Duration) -> Option<u64> {
        let state = self.state();
        let is_asked = state.typing.is_some();
        let left = state.left.as_ref();
        let left = left.filter(|left| !rest(left, is_asked).is_zero());
        left.map(|left| left.question).or(state.typing)
    }

    /// Something has just come from the terminal for this question. The pause after it
    /// begins again.
    pub(crate) fn goes_on(&self, question: u64) {
        let left = &mut self.state().left;
        if left.as_ref().is_some_and(|left| left.question == question) {
            *left = Some(Left::new(question));
        }
    }

    /// Nothing has come from the terminal for this long.
    pub(crate) fn pauses(&self, time: Duration) {
        let mut state = self.state();
        let is_away = state.is_away;
        if let Some(left) = &mut state.left {
            left.for_keys = left.for_keys.saturating_sub(time);
            if !is_away {
                left.for_pastes = left.for_pastes.saturating_sub(time);
            }
        }
    }

    /// The user has gone to another window, or is back.
    pub(crate) fn goes_away(&self, is_away: bool) {
        let mut state = self.state();
        state.is_away = is_away;
        // The pause after the return is a whole one.
        if is_away
            && let Some(left) = &mut state.left
            && !left.for_pastes.is_zero()
        {
            left.for_pastes = PAUSE;
        }
    }

    /// Hold a typed character until ede looks at it, because it can be one of a
    /// [`Secret`]: the queue of what comes from the terminal is ordinary memory.
    pub(crate) fn hold_key(&self, ch: char) -> Held {
        let mut state = self.state();
        if state.closed {
            return Held::No;
        }
        let Some(area) = &mut state.area else {
            return Held::No;
        };
        let (first, waiting) = area.keys;
        if waiting == KEYS {
            return Held::Full;
        }
        area.key(first + waiting)
            .copy_from_slice(&u32::from(ch).to_ne_bytes());
        area.keys.1 += 1;
        Held::Yes
    }

    /// Take the oldest character that waits. `None` once everything was wiped.
    pub(crate) fn take_key(&self) -> Option<char> {
        let mut state = self.state();
        let area = state.area.as_mut()?;
        let (first, waiting) = area.keys;
        if waiting == 0 {
            return None;
        }
        let place = area.key(first);
        let ch = char::from_u32(u32::from_ne_bytes((&*place).try_into().ok()?));
        wipe(place);
        area.keys = ((first + 1) % KEYS, waiting - 1);
        ch
    }

    /// Remember `secret` for `key` until ede closes, in the place of what was
    /// remembered for it before. `is_wanted` is asked at a moment when nobody
    /// can wipe anything.
    pub(crate) fn remember(&self, key: Key, secret: Secret, is_wanted: impl FnOnce() -> bool) {
        if !self.can_remember() {
            return;
        }
        let mut state = self.state();
        if state.closed || !is_wanted() {
            return;
        }
        state.forget(|other| *other == key);
        if state.remembered.len() == REMEMBERED {
            let (_, oldest) = state.remembered.remove(0);
            state.free(oldest);
        }
        if state.remembered.is_empty() {
            (state.system.hide)();
        }
        state.remembered.push((key, secret.slot));
        drop(state);
        // The slot is the vault's now.
        std::mem::forget(secret);
    }

    /// Whether something is remembered for `key`.
    pub(crate) fn has(&self, key: &Key) -> bool {
        self.state()
            .remembered
            .iter()
            .any(|(other, _)| other == key)
    }

    /// Read what is remembered for `key`.
    pub(crate) fn recall<R>(&self, key: &Key, read: impl FnOnce(&str) -> R) -> Option<R> {
        let mut state = self.state();
        let slot = state
            .remembered
            .iter()
            .find_map(|(other, slot)| (other == key).then_some(*slot))?;
        Some(read(state.text(slot)))
    }

    /// Wipe what is remembered for `key`.
    pub(crate) fn forget(&self, key: &Key) {
        self.state().forget(|other| other == key);
    }

    /// Whether something is remembered for `owner`.
    pub(crate) fn remembers(&self, owner: &Owner) -> bool {
        let state = self.state();
        state.remembered.iter().any(|(key, _)| key.owner == *owner)
    }

    /// Wipe all that is remembered for `owner`.
    pub(crate) fn forget_owner(&self, owner: &Owner) {
        self.state().forget(|key| key.owner == *owner);
    }

    /// Wipe what is remembered for the targets of ede that `is_kept` does not
    /// know.
    pub(crate) fn keep_targets(&self, is_kept: impl Fn(&str) -> bool) {
        self.state()
            .forget(|key| key.owner.is_target && !is_kept(&key.owner.name));
    }

    /// Wipe everything, also what is being typed. Nothing comes in afterwards.
    pub(crate) fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        state.remembered.clear();
        if let Some(area) = &mut state.area {
            wipe(area.all());
            area.lengths = [None; SLOTS];
            area.keys = (0, 0);
        }
    }

    /// Whether the whole area holds zeros.
    #[cfg(test)]
    pub(crate) fn is_wiped(&self) -> bool {
        let mut state = self.state();
        let area = state.area.as_mut();
        area.is_none_or(|area| area.all().iter().all(|byte| *byte == 0))
    }
}

/// What became of a typed character (see [`Vault::hold_key`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Held {
    /// It waits.
    Yes,
    /// ede has to take one first.
    Full,
    /// It can not wait here. No [`Secret`] was typed yet, or ede ends.
    No,
}

/// Exists while a question is open (see [`Vault::typing`]).
#[derive(Debug)]
pub(crate) struct Typing {
    /// Tells the question from those before and after it.
    question: u64,
    vault: Vault,
}

impl Typing {
    pub(crate) fn question(&self) -> u64 {
        self.question
    }

    /// The question closes without the user, who can be typing the answer. What they
    /// type until they have paused for [`PAUSE`] is for it all the same, and with that
    /// for nothing else (see [`Vault::question`]).
    pub(crate) fn leave(self) {
        self.vault.state().left = Some(Left::new(self.question));
    }
}

impl Drop for Typing {
    fn drop(&mut self) {
        let mut state = self.vault.state();
        // The next question can be open already.
        if state.typing == Some(self.question) {
            state.typing = None;
        }
    }
}

/// A text in the locked memory. It is overwritten when this is dropped.
pub(crate) struct Secret {
    vault: Vault,
    slot: usize,
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Secret").finish_non_exhaustive()
    }
}

impl Secret {
    /// Read the text. It must not be copied to other memory.
    pub(crate) fn read<R>(&self, read: impl FnOnce(&str) -> R) -> R {
        read(self.vault.state().text(self.slot))
    }

    /// Add `text` at the end. Nothing is added when it does not fit.
    pub(crate) fn push(&mut self, text: &str) -> bool {
        let mut state = self.vault.state();
        if state.closed {
            return false;
        }
        let Some(area) = &mut state.area else {
            return false;
        };
        let length = area.lengths[self.slot].unwrap_or_default();
        let Some(room) = area.slot(self.slot).get_mut(length..length + text.len()) else {
            return false;
        };
        room.copy_from_slice(text.as_bytes());
        area.lengths[self.slot] = Some(length + text.len());
        true
    }

    /// Add the text of `other` at the end. Nothing is added when it does not
    /// fit.
    pub(crate) fn append(&mut self, other: &Self) -> bool {
        debug_assert!(Arc::ptr_eq(&self.vault.0, &other.vault.0));
        let mut state = self.vault.state();
        if state.closed {
            return false;
        }
        let Some(area) = &mut state.area else {
            return false;
        };
        let [length, added] =
            [self.slot, other.slot].map(|slot| area.lengths[slot].unwrap_or_default());
        if length + added > BYTES {
            return false;
        }
        let from = other.slot * BYTES;
        area.all()
            .copy_within(from..from + added, self.slot * BYTES + length);
        area.lengths[self.slot] = Some(length + added);
        true
    }

    /// Take the last character away.
    pub(crate) fn pop(&mut self) {
        let mut state = self.vault.state();
        let text = state.text(self.slot);
        let start = text
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(start, _)| start);
        self.cut(&mut state, start);
    }

    /// Take everything away.
    pub(crate) fn clear(&mut self) {
        let mut state = self.vault.state();
        self.cut(&mut state, 0);
    }

    fn cut(&self, state: &mut State, length: usize) {
        if let Some(area) = &mut state.area
            && area.lengths[self.slot].is_some()
        {
            wipe(&mut area.slot(self.slot)[length..]);
            area.lengths[self.slot] = Some(length);
        }
    }

    /// How many characters the user sees in it.
    pub(crate) fn characters(&self) -> usize {
        self.read(|text| text.graphemes(true).count())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.vault.state().free(self.slot);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        Key {
            owner: Owner {
                name: name.into(),
                is_target: true,
            },
            server: ["rt".into(), "web1.example.com".into(), "22".into()],
            question: "rt@web1.example.com's password: ".into(),
        }
    }

    fn typed(vault: &Vault, text: &str) -> Secret {
        let mut secret = vault.secret().unwrap();
        assert!(secret.push(text));
        secret
    }

    fn recalled(vault: &Vault, key: &Key) -> Option<String> {
        vault.recall(key, str::to_owned)
    }

    #[test]
    fn a_text_is_edited_in_place_and_leaves_nothing() {
        let vault = Vault::for_tests(true);
        assert!(!vault.can_remember());
        let mut secret = typed(&vault, "pässe\u{301}");
        assert_eq!(secret.characters(), 5);
        secret.pop();
        assert_eq!(secret.read(str::to_owned), "päss");
        secret.pop();
        secret.pop();
        secret.pop();
        assert_eq!(secret.read(str::to_owned), "p");
        secret.pop();
        secret.pop();
        assert!(vault.is_wiped());
        assert!(secret.push("one"));
        assert!(!vault.is_wiped());
        secret.clear();
        assert!(vault.is_wiped());
        assert!(secret.push(&"x".repeat(BYTES - 1)));
        assert!(!secret.push("é"), "it does not fit");
        assert_eq!(secret.characters(), BYTES - 1);
        assert!(secret.push("y"));
        assert!(!secret.push("z"));
        drop(secret);
        assert!(vault.is_wiped());
    }

    /// No other process has the area, not even for the moment before a program
    /// that ede starts takes its place, and no crash dump.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_area_stays_with_ede() {
        let vault = Vault::for_tests(true);
        let _secret = typed(&vault, "one");
        let start = vault.state().area.as_ref().unwrap().start.as_ptr() as usize;
        let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut is_here = false;
        let flags = maps.lines().find_map(|line| {
            let range = line
                .split(' ')
                .next()
                .and_then(|range| range.split_once('-'));
            let address = |text: &str| usize::from_str_radix(text, 16).ok();
            if let Some((from, to)) = range.and_then(|(from, to)| address(from).zip(address(to))) {
                is_here = (from..to).contains(&start);
            }
            line.strip_prefix("VmFlags:").filter(|_| is_here)
        });
        let flags: Vec<_> = flags.unwrap().split_ascii_whitespace().collect();
        assert!(flags.contains(&"dc"), "copied: {flags:?}");
        assert!(flags.contains(&"dd"), "dumped: {flags:?}");
    }

    #[test]
    fn a_paste_goes_behind_what_is_typed() {
        let vault = Vault::for_tests(true);
        let mut secret = typed(&vault, "pass");
        let pasted = typed(&vault, "wörd");
        assert!(secret.append(&pasted));
        assert_eq!(secret.read(str::to_owned), "passwörd");
        assert_eq!(pasted.read(str::to_owned), "wörd");
        let long = typed(&vault, &"x".repeat(BYTES - 8));
        assert!(!secret.append(&long), "one byte too many");
        assert_eq!(secret.read(str::to_owned), "passwörd");
        secret.pop();
        assert!(secret.append(&long));
        assert_eq!(secret.characters(), 7 + BYTES - 8);
        drop((secret, pasted, long));
        assert!(vault.is_wiped());
    }

    #[test]
    fn the_vault_knows_which_question_is_open() {
        let vault = Vault::for_tests(true);
        assert_eq!(vault.question(), None);
        let (one, other) = (vault.typing(), vault.clone().typing());
        assert_ne!(one.question(), other.question());
        assert_eq!(vault.question(), Some(other.question()));
        drop(one);
        assert_eq!(vault.question(), Some(other.question()));
        drop(other);
        assert_eq!(vault.question(), None);
        // The number of a closed question does not come back.
        assert_eq!(vault.typing().question(), 3);
    }

    /// After a question that closed by itself, what comes is for that one until the
    /// user has paused.
    #[test]
    fn the_vault_knows_how_long_a_question_goes_on() {
        let vault = Vault::for_tests(true);
        let most = PAUSE - Duration::from_millis(1);
        vault.typing().leave();
        assert_eq!((vault.question(), vault.open_question()), (Some(1), None));
        vault.pauses(most);
        assert_eq!(vault.question(), Some(1));
        vault.goes_on(1);
        vault.pauses(most);
        assert_eq!(vault.question(), Some(1));
        // The pause can come in pieces.
        vault.pauses(PAUSE - most);
        assert_eq!(vault.question(), None);
        // A paste that took its time ends.
        vault.goes_on(1);
        assert_eq!(vault.question(), Some(1));

        // The next question waits for that as well.
        let two = vault.typing();
        assert_eq!(
            (vault.question(), vault.open_question()),
            (Some(1), Some(2))
        );
        vault.goes_on(2);
        vault.pauses(PAUSE);
        assert_eq!(vault.question(), Some(2));
        vault.goes_on(2);
        // It closes by itself as well, or the user answers it.
        two.leave();
        vault.pauses(most);
        vault.goes_on(1);
        assert_eq!(vault.question(), Some(2));
        vault.pauses(most);
        assert_eq!(vault.question(), None);
        drop(vault.typing());
        assert_eq!(vault.question(), None);
    }

    /// Typed characters wait in the area, in their order.
    #[test]
    fn typed_characters_wait_in_the_area() {
        let vault = Vault::for_tests(true);
        assert_eq!(vault.hold_key('a'), Held::No, "nothing to type into");
        let secret = vault.secret().unwrap();
        assert_eq!(vault.take_key(), None);
        for round in 0..3 {
            let text: Vec<_> = ('ä'..).take(KEYS - round).collect();
            for ch in &text {
                assert_eq!(vault.hold_key(*ch), Held::Yes);
            }
            if round == 0 {
                assert_eq!(vault.hold_key('b'), Held::Full);
            }
            let taken: Vec<_> = std::iter::from_fn(|| vault.take_key()).collect();
            assert_eq!(taken, text, "{round}");
            assert!(vault.is_wiped(), "{round}");
        }
        vault.hold_key('z');
        vault.close();
        assert!(vault.is_wiped());
        assert_eq!(vault.take_key(), None);
        assert_eq!(vault.hold_key('z'), Held::No);
        drop(secret);
    }

    #[test]
    fn the_system_locks_the_area() {
        let vault = Vault::with(System { lock, hide: || {} });
        let secret = typed(&vault, "a");
        assert!(vault.can_remember());
        drop(secret);
    }

    /// What the system itself says about the area: not in swap, not in a crash
    /// dump, and not in the programs that ede starts.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_area_is_kept_out_of_swap_and_dumps() {
        let vault = Vault::with(System { lock, hide: || {} });
        let _secret = typed(&vault, "a");
        let start = vault.state().area.as_ref().unwrap().start.as_ptr() as usize;
        let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut is_here = false;
        let flags = maps.lines().find_map(|line| {
            let range = line.split(' ').next().unwrap().split_once('-');
            let range = range.map(|(from, to)| {
                let address = |text| usize::from_str_radix(text, 16);
                (address(from), address(to))
            });
            if let Some((Ok(from), Ok(to))) = range {
                is_here = (from..to).contains(&start);
            }
            line.strip_prefix("VmFlags:").filter(|_| is_here)
        });
        let flags: Vec<_> = flags.expect("the area").split_whitespace().collect();
        for flag in ["lo", "dd", "dc"] {
            assert!(flags.contains(&flag), "no {flag} in {flags:?}");
        }
    }

    #[test]
    fn an_answer_is_remembered_for_its_own_question_only() {
        let vault = Vault::for_tests(true);
        vault.remember(key("web1"), typed(&vault, "first"), || true);
        assert_eq!(recalled(&vault, &key("web1")).as_deref(), Some("first"));
        let mut other = key("web1");
        other.owner.is_target = false;
        assert_eq!(recalled(&vault, &other), None);
        for index in 0..3 {
            let mut other = key("web1");
            other.server[index] = "other".into();
            assert_eq!(recalled(&vault, &other), None);
        }
        let mut other = key("web1");
        other.question = "Password: ".into();
        assert_eq!(recalled(&vault, &other), None);
        assert_eq!(recalled(&vault, &key("web2")), None);

        vault.remember(key("web1"), typed(&vault, "second"), || true);
        assert_eq!(recalled(&vault, &key("web1")).as_deref(), Some("second"));
        assert!(vault.remembers(&key("web1").owner));
        assert!(!vault.remembers(&key("web2").owner));
        vault.forget_owner(&key("web1").owner);
        assert_eq!(recalled(&vault, &key("web1")), None);
        assert!(vault.is_wiped());
    }

    #[test]
    fn the_oldest_answer_makes_room() {
        let vault = Vault::for_tests(true);
        for index in 0..=REMEMBERED {
            let name = format!("web{index}");
            vault.remember(key(&name), typed(&vault, &name), || true);
        }
        assert_eq!(recalled(&vault, &key("web0")), None);
        assert_eq!(recalled(&vault, &key("web1")).as_deref(), Some("web1"));
        assert_eq!(recalled(&vault, &key("web12")).as_deref(), Some("web12"));
        let held: Vec<_> = (REMEMBERED..SLOTS)
            .map(|slot| {
                // The last two are for the next question and a paste.
                assert_eq!(vault.has_room(), slot < SLOTS - 1);
                typed(&vault, "x")
            })
            .collect();
        assert!(!vault.has_room());
        assert!(vault.secret().is_none());
        drop(held);
        for index in 1..=REMEMBERED {
            vault.forget(&key(&format!("web{index}")));
        }
        assert!(vault.is_wiped());
    }

    #[test]
    fn closing_wipes_everything_and_lets_nothing_in() {
        let vault = Vault::for_tests(true);
        vault.remember(key("web1"), typed(&vault, "remembered"), || true);
        let mut typing = typed(&vault, "typing");
        let late = typed(&vault, "late");
        vault.close();
        assert!(vault.is_wiped());
        assert!(!typing.push("more"));
        assert_eq!(typing.read(str::to_owned), "");
        vault.remember(key("web2"), late, || true);
        assert!(vault.secret().is_none());
        assert_eq!(recalled(&vault, &key("web2")), None);
        assert!(!vault.remembers(&key("web1").owner));
        assert!(vault.is_wiped());
    }

    #[test]
    fn nothing_is_remembered_without_locked_memory() {
        let vault = Vault::for_tests(false);
        let secret = typed(&vault, "a");
        assert!(!vault.can_remember());
        vault.remember(key("web1"), secret, || true);
        assert_eq!(recalled(&vault, &key("web1")), None);
        assert!(vault.is_wiped());
    }
}
