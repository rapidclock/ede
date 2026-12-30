# 11b — Unsaved edits after a crash

Stage version `0.5.0-dev.11.2`. Base `feat/ssh-and-unlimited-tabs` with stage
[11a](11a_save_all.md) merged. Built between stages 11a and 12; the numbers of
the other stages stay as they are. Implementation branch
`claude/project-thread-hrkaam`.

## Outcome

Unsaved edits to a file with a name survive the end of ede, whatever ended it: a
crash, `kill -9`, a closed terminal window, a power cut. While the user edits, ede
backs them up every five seconds, as it does with scratches. Afterwards the Tabs
have their edits again, as unsaved changes, for files on this computer and on
servers. When a file changed meanwhile, ede says so, and nothing is written over
it unless the user decides that.

**Why.** Told that a crash still loses unsaved edits, the user answered on
2026-12-29: "hmm that does not seem to align with the resilience & reliability core
principle of ede right?" The proposal that followed was: "ede backs up unsaved edits
to every named file the same way, local and on servers, and brings them back as
unsaved changes after a crash. If the file changed meanwhile, it warns you before
anything is overwritten." The user: "Ok lets do what you suggest." (decision 28 in
the [overview](overview.md#by-the-user)).

**What it changes in the approved plan.** The staged plan of 2026-12-24 left this
out on purpose. These places said so, and are replaced by this stage:

- [Overview, "Out of scope"](overview.md#out-of-scope): "protecting unsaved edits
  to named files against a crash of ede (unchanged from `0.4.0`)".
- [Stage 11, "Quit and kill in every
  state"](11_quit_and_reopen.md#quit-and-kill-in-every-state): "Unsaved edits are
  lost", and in "Coming back": "Edits made after that and never kept are lost with
  the crash".
- The README of stage 11: "when ede or the computer crashes, the unsaved changes of
  a file are lost."
- The limit of the first release in
  [05 — Scratch recovery](../001_initial_mvp/05_scratch_recovery.md): "General
  recovery of unsaved named-file edits is outside this stage."

**What stays.** Quit asks about unsaved files as before. Edits that were discarded
never come back. The save that Keep Edits takes the place of at Quit is still not
made later (the user was told this with the proposal). Scratches keep their own
checkpoints.

## Terms

- **Backup list**: the file `backup` in the Instance's folder. It says which of the
  Instance's working files hold unsaved edits.
- **Backed up**: the Tab's present text can be read again after a power cut.
- **Kept edits**: the unsaved edits on a Tab's row in the profile ([stage
  11](11_quit_and_reopen.md#keeping-edits-at-quit)). Until now they came only from
  Keep Edits. Now they come from a crash as well, and also for files on this
  computer.
- **To take over**: to put the edits of an Instance that ended on the rows of their
  Tabs.

## What is backed up

Every Tab of a named file that has unsaved changes, whoever made them (typing,
paste, Replace All), awake or asleep, on this computer or on a server, in every
Session of the Instance. Also a Tab whose save was uncertain or waits for its
server.

Not backed up, because nothing can be lost or something else has it:

| Tab | Why |
| --- | --- |
| Scratch, also one that came from piped input | Has its checkpoints. |
| Stdin while it is read, followed files, HTTP(S) addresses, saved versions opened for comparison | Read-only. |
| A Tab whose text is exactly the kept edits of its row | The row has it. |

## When

- **Every five seconds while there is something new.** The time is that of the
  setting `checkpoint_interval_seconds`, which so far was only for scratches. The
  first edit starts it. An Instance in which nothing is edited writes nothing.
- **At once when a save starts**, unless the text that it writes is backed up
  already. The save goes on meanwhile, but it puts the new file in the place of the
  old one only when that backup has ended, however it ended. So after a crash at any
  moment ede knows its own text when it finds it in the file, and does not take it
  for somebody else's.
- **At once when a backed-up text has moved** to other working files (below).
- **When ede has to end** without a Quit (see [How ede ends](#how-ede-ends)).

So the most that a crash can take is what was typed in the last five seconds, and
the moment that the backup needs.

## How

**ede does not copy texts for this.** The working files of a document
([stage 01](01_working_files.md)) already hold every edit: nothing that was written
in them is written over, a new text only adds to them. What was missing is that they
reach the disk, and that somebody can find the text in them. A backup therefore

1. waits for the disk to have the document's `text`, `lines` and `tree`,
2. appends an **entry** to the backup list and waits for the disk to have that.

Its cost does not depend on the size of the file, and it needs almost no disk
space. The undo history (`history`) is not part of it.

**An entry** names the Tab and its Session, the folder of the working files, the
lengths that those files have, and three texts in them:

- the **base**: the file as ede last read or saved it,
- the **text** with the edits,
- while a save runs or its outcome is not known, the text that this save **writes**.

It also has what stage 11 keeps with kept edits (path, format, what ede noted about
the file), which kept edits of the row are part of the text, the caret, the selection
and the scroll position, the time, and a number of its own, by which the edits are
known later.

**The list** starts with letters and a version number. Every entry has its length
and a CRC-32. The newest entry of a Tab counts. Another kind of entry says that the
backup of a Tab has **ended**. When the list is larger than 1 MiB and less than half
of it counts, it is written anew beside the old one, synced and renamed over it.

**Threads.** The owner of the documents says which are not backed up in their
present state. That reads no file. One thread, `ede-backup`, waits for the disk and
writes the list. Typing never waits for it.

**macOS.** `fsync` passes the working files to the disk, and `F_FULLFSYNC` on the
list makes the disk write all of it. So one entry, or the entries of many Tabs
together, need one full sync.

### Working files with a backup are held

A folder that an entry names is **held**: nothing in it is removed, renamed or
shortened. Every way that removes a document's folder asks for that first: closing
a Tab, putting another generation in its place, and the end of ede. A held folder
that nobody uses any more goes when a newer entry names another folder, or when the
backup has ended, and not before the disk has that entry.

- **A new generation** (compaction, Replace All, a refresh) lies in a new folder.
  The old one stays until the entry for the new one is on the disk.
- **Compaction keeps the text** and gives its files names in the new folder. When
  the old folder is held, they get a second name (a hard link) and are not renamed.
  Where the file system has no hard links, the text is copied.
- A document that sleeps is backed up from its closed files. It does not wake for
  that, and a backup does not keep it awake.

### When a backup ends

| What happens | What the list gets |
| --- | --- |
| The Tab is saved, also by Save As, Overwrite and Save All | "Ended", or a new entry when the user has typed meanwhile |
| Undo leads back to the saved text | "Ended" |
| **Discard** when a Tab or its Session is closed | "Ended", and the disk has that **before the Tab's row goes**. When that can not be written, the working files are removed instead. |
| Discard at Quit | Nothing yet: the user can still cancel the Quit, and then the edits are still there. |
| Keep Edits at Quit | "Ended", once the row has the kept edits |
| Quit has asked everything and ends ede | The whole list is removed, and the disk has that, before the first working file goes |
| The Tab moves to another Session, or its file is renamed in ede | Nothing: the Tab is the same |

A crash in the middle of a Quit, or while its questions are open, brings all edits
back that were not saved or kept by then.

### When a backup fails

The status row of the Tab says `Unsaved edits are not backed up: No space left on
device (os error 28)`, once for each reason, and Tab details keep it. ede tries
again after the interval. Editing and saving go on. When it works again, the message
goes.

A document whose working files could not be synced does not count as backed up
until it has new ones: after such an error a second sync can succeed without
having written anything. It gets them by compaction, with its text copied.

## How ede ends

| End | What happens to unsaved edits |
| --- | --- |
| Quit | As the user decided for each file. Nothing is taken over later. |
| The terminal window is closed (SIGHUP), SIGTERM, SIGINT; the terminal is lost | One last backup without waiting for the interval, then ede ends as before. Held folders and the list stay. |
| ede fails and ends itself (panic, a failed worker) | The same when the document's owner still answers, else the last backup counts. |
| `kill -9`, out of memory | The last backup counts. |
| Power cut, the computer crashes | The last backup counts. |

While edits are left behind, the catalog stays in the form that ede 0.4.x refuses,
so that an old version does not clean them up.

## Taking over

**Who and when.** Every start of ede, before it shows a Session, and every running
Instance of the profile, which looks for others that have ended every two seconds.
So when one of two terminal windows is closed, the other one has the edits a moment
later. It is also done before a Tab or a Session is closed, moved or removed, so
that nothing goes while edits to it lie elsewhere.

**How**, under the registry lock, for each Instance that has ended (its `lease` is
free) and has a backup list:

1. Read the list. An incomplete last entry was never confirmed and is ignored.
2. Move the folder of each entry into the recovery store, as the object with the
   entry's number, and wait for the disk to have the new names.
3. Put them on their Tabs' rows as kept edits, in one change of the catalog.
4. Remove the list, then everything else of that Instance, as today.

Each step can be repeated: when ede is killed in between, the next one finds the
folder at its new place, or the kept edits on the row already, and goes on. When a
step fails, all is left as it is, nothing of that Instance is removed, and ede says
`Unsaved edits of an ede that ended could not be taken over: REASON. ede tries
again.`

**Which row.**

| The Tab's row | The edits |
| --- | --- |
| Is there, without kept edits | Go on the row. |
| Has kept edits that are part of this text | Take their place. |
| Has other kept edits, or the Tab is gone or no named file any more | Become an untitled Tab with the text, at the end of the same Session, or of `default` when that is gone. |

When two Instances have edits to the same Tab, the newer ones go on the row and the
older ones become an untitled Tab. Nothing is thrown away. The status row says `Other
unsaved edits to app.conf are in Scratch 3`.

**A damaged list.** An entry whose bytes are wrong is left out, and the others are
taken over. ede says which folder the rest is in, and leaves it there. The same goes
for a list with a newer version number.

**What is on the row.** Kept edits have a second form: in place of two or three
files, one folder with the working files, their lengths and where the texts are in
them. Everything stage 11 does with kept edits works with both.

## What the user sees

**Kept edits come back as in stage 11**, now also for files on this computer: the
Tab has its `*` from the start, it gets the edits when it is loaded, one Undo leads
back to the base, and they stay in the profile until the user saves or discards
them. A second crash before that loses nothing. For a file on a server they come
after Reconnect, and until then Save Copy to This Computer writes them to a file.

**The first text.** After the start, and in a window that took edits over, the
status row says

- `Restored your unsaved edits to a.txt`
- `Restored your unsaved edits to a.txt and 4 other files`, when the Tab on screen
  is one of them
- `Restored unsaved edits to 5 files`, when it is not
- with `, 3 of them in other Sessions: docs, site @ web1` when that is so.

**Each Tab** says when it is shown first what became of its file. On this computer
ede compares the contents with the base, not the times, as the user can have
restored a backup or changed the disk:

| The file | Status row | Then |
| --- | --- | --- |
| Is as it was | `Restored your unsaved edits to a.txt` | Save works as usual. |
| Has the text already, because a save was just done | `Your edits to a.txt are already saved` | The Tab has no unsaved changes. |
| Has the text of a save that was under way, and the user had gone on typing | `Restored your unsaved edits to a.txt` | That text is the base. |
| Has another text | `Restored your unsaved edits to a.txt. The file changed on disk meanwhile, so Save will not write over it.` | Save shows the conflict with **Keep Editing**, **Open Saved Version**, **Save As**. |
| Is gone | `Restored your unsaved edits to a.txt. The file is gone, Save As writes it again.` | Save As. |
| Can not be read, or is no file any more | `Restored your unsaved edits to a.txt. The file could not be compared (REASON), so Save will not write over it.` | Save As. |

For a file on a server the texts name the server, and Save asks as in stage 11, with
**Overwrite** as the fourth choice, because these are kept edits (decision 25). Save
on this computer has no such button, as decided there.

**When the edits can not be read** (a damaged disk): the Tab opens the file, and says
`The unsaved edits to a.txt could not be read and were left in the profile`, as for
damaged kept edits.

**Closing** a Tab with kept edits that was not loaded yet asks `This Tab has kept
edits that are not saved. Discard them?` with **Discard** and **Cancel**. Close Session
lists them: `2 Tabs have kept edits that are not saved. Closing discards them.`

**Quit** asks about the Tabs that are loaded, as always. Kept edits of Tabs that were
not shown yet stay kept, and are there at the next start.

**The Sessions pane** says `2 kept edits` for a local Session, too.

**Save All** loads such Tabs and saves them ([stage 11a](11a_save_all.md)). **Find**
and **Replace All** search the text that the Tab has, so they load a Tab with kept
edits first; other Tabs that were not loaded yet are still read from their files.
**Delete** in the folder panel counts kept edits as unsaved edits in its second
question.

**In a window that was open all the time:** a Tab of the file without unsaved changes
is loaded again and has the edits. One with unsaved changes of its own keeps those;
closing it asks about the others, as stage 11 says for edits that another window
kept.

## Privacy, space, older versions

- **Privacy.** The backup makes no new copy of any text. What is new is that the
  working files of unsaved Tabs stay after a crash until the user has saved or
  discarded the edits. They are protected as before: only the user can read them, in
  the profile. ede has no switch for it: the text is on the disk anyway while ede
  runs, and a crash can not be asked. A disk that must not hold a text needs
  encryption, as for scratches.
- **Disk space.** An entry has some hundred bytes. After a crash, edits take the
  space that the open file took before. For a large file that is a copy of it, until
  the edits are saved or discarded.
- **Memory.** Some words for each Tab with unsaved edits. Waiting for the disk makes
  ede's memory smaller on Linux, where unwritten working files count as memory.
- **ede 0.4.x** refuses a profile in which edits wait to be taken over, and one with
  kept edits (`Unknown session tab kind`), and changes nothing in it. It can open the
  profile again when they are saved or discarded and 0.5.0 has quit.

## Not included

- The undo history over a crash. One Undo leads back to the file.
- What was typed after the last backup.
- Backups of scratches when the terminal is closed: they have their last checkpoint,
  as before. *(To be looked at while building: when it is as simple as for files, it
  is added here.)*
- A list of the edits of all crashes with a choice for each. The Tabs are the list.
- A disk that says that it has written something and has not.

## README

"Edits kept when you quit" becomes "Kept edits": after Quit and after a crash, on
this computer and on servers, how often, what is lost at most, what happens when the
file changed, how long they are kept, two windows, that closing the terminal window
counts as a crash. The parts on saving and recovery, on the setting, on older
versions, on SIGHUP and on the working files are corrected. "What 0.5.0 does not
do" loses its line about this, if it has one.

## Acceptance and checks

In every check "killed" means `kill -9` of the real program or an Instance whose
end removes nothing.

| Check | Criterion |
| --- | --- |
| C1 | **A crash loses no backed-up edit.** Type into a local file, wait for the backup, kill, start: the file is unchanged, the Tab has `*` and the text, one Undo gives the file, Save writes it. The same with an edit by Replace All in 20 Tabs, most of them asleep, over two Sessions. |
| C2 | **On a server.** The same with files on a server: not connected after the start, `2 kept edits`, Save Copy writes the text, Reconnect brings it back. With the file changed on the server: the warning, and Overwrite. |
| C3 | **Every row of the table of outcomes** for a local file, with its text, and what Save does then. No outcome writes to the file without the user. The same size and time with another content counts as changed; another inode and time with the same content does not. |
| C4 | **Discarded stays discarded.** Discard when closing a Tab, when closing a Session, and in a completed Quit, each followed by a kill at every step after it, and with the list not writable: the edits do not come back. |
| C5 | **Not decided comes back.** A kill while Quit asks its second question, after Discard for the first file: both are back. A kill after Keep Edits and before the end of ede: once, not twice. |
| C6 | **Saved is saved.** A kill at every step of a save, on this computer and on a server, with and without more typing before and meanwhile: the outcome is one of the first three rows of the table, never "changed meanwhile". A save goes on when the backup before it fails. |
| C7 | **Undo to the saved text**, then a kill: nothing comes back. |
| C8 | **The closed terminal.** SIGHUP, SIGTERM and SIGINT right after a key, long before the interval ends: the edit is there at the next start. Quit leaves no folder of the Instance and no list. |
| C9 | **Power cut.** With every write that was not synced thrown away (recorded with the fault injector: which files were synced before which entry), each entry that is on the disk can be read whole. An entry that was cut anywhere is ignored, and the one before it counts. |
| C10 | **Working files that move.** A kill before, during and after a compaction, a Replace All and a refresh of a backed-up Tab: the last backup can be read. The same on a file system without hard links (injected). A Tab that sleeps between edit and backup is backed up and stays asleep. |
| C11 | **Taking over can be interrupted.** A kill at each step of it, and a failing catalog, then another start: every edit is there once. Two starts at the same time: the same. |
| C12 | **A second window.** Two Instances show the same Session, one is killed: within 5 seconds the other has the edits in a Tab without changes, and keeps its own in one with changes. Closing a Tab or the Session in it at once, before it has noticed: it asks, or has the edits, and loses none. |
| C13 | **Two texts for one file** from two killed Instances: the newer in the Tab, the older in an untitled Tab, and the status row says where. A Tab or Session that is gone: an untitled Tab. |
| C14 | **Twice.** Restored, more typed, backed up, killed again: the newest text, once. Restored, not shown, killed again; restored, quit without showing it: still there. |
| C15 | **Damage.** A changed byte in an entry, a missing file, a cut `tree`, a newer version number: the others are restored, the Tab opens its file with the message, nothing is removed. |
| C16 | **A failing backup** is told once for each reason, tried again and then right. After a failed sync of a working file the Tab does not count as backed up until it has new files. |
| C17 | **Cost.** One backup with a file of 1 GiB takes no longer than with one of 1 KiB, and no key waits for it. 2,000 Tabs changed by Replace All are backed up within 10 seconds on the test machine without a key waiting. No backup is written while nothing changes. The limit of 256 MB holds in the existing test with constrained memory. |
| C18 | **Start.** 2,000 backed-up Tabs, killed: the first text shows within 1 second on the test machine, and all have their edits. |
| C19 | **ede 0.4.0** refuses a profile after the crash and one with kept edits, and leaves every byte. After saving and Quit it opens it. |
| C20 | **Private.** Folders 0700 and files 0600 at every place, also with another umask; a link put in the place of a folder or file is not followed. After saving or discarding nothing of the text is left in the profile. |
| C21 | **Random orders.** A random test with a model: edits in several Tabs and Instances, saves, undo, discards, closes, moves between Sessions, sleep, compaction, Quit with each answer, kills at any moment, other programs changing files, starts. After each start every text that was backed up and not decided is in exactly one Tab, no text that was discarded is anywhere, and no file has changed without a save. |
| C22 | **Find, Replace All, Delete, Save All** with kept edits in Tabs of this computer that were not loaded: matches are those of the text with the edits, Delete asks its second question, Save All saves them. |
| C23 | Terminal tests: type, wait, `kill -9`, start; close the terminal; with a changed file the conflict dialog. |
| Regression | The tests of stages 01, 03, 11 and 11a, and of scratches. The check of stage 01 "no working files left after a crash" now applies to Tabs without unsaved edits. |

Mutation checks:

- With the entry written before the working files are synced, C9 fails.
- With a folder removed although it is held, C10 fails.
- With text renamed and not linked by compaction, C10 fails.
- With the row removed before "ended" is on the disk, C4 fails.
- With the list left at the end of Quit, C4 fails.
- With discard at Quit ending the backup at once, C5 fails.
- With "ended" left out after Keep Edits, C5 fails.
- With the text of a running save left out of the entry, C6 fails.
- With a save that does not wait for its backup, C6 fails.
- With files compared by size and time, C3 fails.
- With the last backup at a signal left out, C8 fails.
- With an Instance's folder removed before the catalog has its edits, C11 fails.
- With the catalog written in the form of 0.4.0 while edits are left, C19 fails.
- With other kept edits replaced on the row, C13 fails.
- With nothing taken over before a close, C12 fails.

## Implementation notes and amendments

To be written while building.

## Validation record

Status: pending. No check has been run.

**Measured before the design** (4-core Linux machine, ext4, release of Python, not
ede's code): appending to three files of a document, syncing them and appending a
synced entry took 0.7 ms (median of 50; 90% under 2.5 ms), with a text of 1 GiB 0.8 ms.
Syncing the files of 2,000 documents with 50 KiB of new data each took 2.5 seconds.

**Tried before the design**, with the code of stage 11 and a test that was thrown
away: a process opened a file, edited it in a loop, compacted it once and noted
after each edit the lengths of its working files and where the file's and the
edited text begin in them. It was killed at four different moments. Another process
read both texts whole from the files that were left, for each of the 289 noted
edits whose folder was still the last one.
