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
- [Sessions](../002_sessions/overview.md): "`ede a.txt b.txt` creates one new session
  with the listed files", and [folder
  Sessions](../003_folders/01_folder_sessions.md): "no launch attaches an existing
  folder session". After a crash a start can show the Session that has the edits
  ([below](#what-the-user-sees)). When that Session's folder is gone, the panel says
  so, and the Tabs work.
- Folder Sessions: "A missing folder is reported and can only be closed". A Session
  with kept edits can be shown all the same, as there is no other way to them. Nothing
  can be moved into it until the folder is back.
- Stage 11: a Tab that shows the kept edits of its row unchanged kept its text when
  another window ended them. Now it follows its row.

**What stays.** Quit asks about unsaved files as before. Edits that were discarded
never come back. The save that Keep Edits takes the place of at Quit is still not
made later (the user was told this with the proposal). Scratches keep their own
checkpoints.

## Terms

- **Entry**: a note that says which working files of a document hold unsaved edits
  to a Tab's file, and where in them.
- **Backup list**: the file `backup` in the Instance's folder, which has the entries.
- **Backed up**: the newest entry of a Tab is about its present text, and a power cut
  loses neither.
- **Kept edits**: the unsaved edits on a Tab's row in the profile ([stage
  11](11_quit_and_reopen.md#keeping-edits-at-quit)). Until now they came only from
  Keep Edits. Now they come from a crash as well, and also for files on this
  computer.
- **To take over**: to put the edits of an Instance that ended on the rows of their
  Tabs.

## Rules

The rest of this file is how these are met.

1. **Each Tab of a file with unsaved changes is backed up**, five seconds after a
   change at the latest. ede compares this again and again and does not rely on
   being told.
2. **Only the user ends a backup**: by saving, by undoing to the saved text, by a
   discard, by Keep Edits. Lost files of a document do not end it, as long as those
   are there that a backup needs.
3. **The list decides.** An end is written into the list first, together with the
   kept edits that end with it, and the disk has it before anything else follows from
   it. The Tab's row comes after that. Whoever finds the list later completes what is
   missing on the row.
4. **Working files that an entry names are not touched.**
5. **Nothing is taken off a row for edits that did not contain it**, and nothing is
   thrown away because it has no place. The one exception is a decision of the user
   about a Tab in which they have undone the restored edits and typed something else:
   to save, to discard or to keep that at Quit ends the undone edits too. A crash
   decides nothing, and both are there after it.

## What is backed up

Every Tab of a named file that has unsaved changes, whoever made them (typing,
paste, Replace All), awake or asleep, on this computer or on a server, in every
Session of the Instance. Also a Tab whose save was uncertain or waits for its
server. For a Tab whose text is exactly the kept edits on its row, the list says just
that (below), because the row has the text.

Not backed up, because nothing can be lost or something else has it: scratches, also
those that came from piped input (they have checkpoints); Stdin while it is read,
followed files, HTTP(S) addresses and saved versions opened for comparison (they are
read-only).

## When

- **Every five seconds, while a Tab is not backed up.** The time is that of the
  setting `checkpoint_interval_seconds`, which so far was only for scratches. When the
  user changes the setting, ede compares at once and counts from then on. An Instance in
  which nothing changes writes nothing.
- **At once when a save or a Save As starts**, unless its text is backed up already. The save goes
  on meanwhile, but before it takes the lock for saving and puts the new file in the
  place of the old one, it waits until that backup has ended, however it ended. So
  after a crash at any moment ede knows its own text when it finds it in the file,
  and does not take it for somebody else's.
- **At once** when a close that had already ended a backup was refused. Text that has
  moved to other working files, and a file or Tab that was renamed or moved in ede, come
  with the next comparison: until then the entry before is still right.
- **When ede has to end** without a Quit (see [How ede ends](#how-ede-ends)).

So the most that a crash can take is what was typed in the last five seconds (or the
time of the setting), and the moment that a backup needs.

## How

**ede does not copy texts for this.** The working files of a document
([stage 01](01_working_files.md)) already hold every edit: nothing that was written
in them is written over, a new text only adds to them. What was missing is that they
reach the disk, and that somebody can find the text in them. A backup therefore

1. waits for the disk to have the document's `text`, `lines` and `tree`,
2. appends an entry to the list and waits for the disk to have that.

Its cost does not depend on the size of the file, and it needs almost no disk
space. The undo history (`history`) is not part of it.

**An entry** has a number of its own, by which the edits are known from then on. It
names the Tab, its Session, the path, the folder of the working files, the lengths
that those files have, the page sizes, and three texts in them:

- the **base**: the file as ede last read or saved it,
- the **text** with the edits,
- while a save runs or its outcome is not known, the text that the latest such save
  **writes**.

It also has what stage 11 notes about the file, the numbers of the kept edits that
are part of the text, the caret, the selection and the scroll position, and the time.
For a file on a server it has the target.

**The list** starts with letters and a version number. Every record in it has its
length, twice, and a CRC-32. Only the newest record of a Tab counts, so each has everything
that applies then. A record is

- an **entry**;
- **"ended"**: the Tab has no unsaved edits of this Instance any more, and these kept
  edits have ended with them, as long as the row still has them;
- **"same"**: the text of the Tab is that of the kept edits with this number. Taking
  over does nothing for it, whatever the row has by then. So two windows that have
  the same restored edits do not leave them twice.

Several can be appended and synced together. When the list is larger than 1 MiB and
less than half of it counts, it is written anew beside the old one, synced and renamed
over it.

**Order.** The owner of the documents gives each entry and each "ended" of a Tab the
next number in a sequence. The list takes nothing that is older than what it has of
that Tab. So an entry that was still on its way when the user discarded the edits
does not come after that.

**Threads.** The owner of the documents says which Tabs are not backed up. That reads
no file. One thread, `ede-backup`, waits for the disk and writes entries. It goes in
rounds of at most 64 Tabs, and the text of a save goes first. Typing never waits for
it.

**macOS.** `fsync` passes the working files to the disk, and `F_FULLFSYNC` on the
list makes the disk write all of it. So one round needs one full sync.

### Working files with a backup are held

A folder that the newest entry of a Tab names is **held**: nothing in it is removed,
renamed or shortened. The document and the list own the folder together, from the
moment that the document is looked at for an entry. It goes when neither needs it any
more. For the list that is not before the disk has the newer record, or when the round
that looked at it has failed.

- **A new generation** (compaction, Replace All, a refresh) lies in a new folder.
  The old one stays until the entry for the new one is on the disk.
- **Compaction keeps the text** and gives its files names in the new folder. When
  the old folder is held, they get a second name (a hard link) and are not renamed.
  Where the file system has no hard links, the text is copied.
- A document that sleeps is backed up from its closed files. It does not wake for
  that, and a backup does not keep it awake.
- A document whose files are not at their names in its folder, which can be after a
  failed rename, gets new files first, as after a failed sync (below).

### When a backup ends

| What happens | What is written, in this order |
| --- | --- |
| The Tab is saved, also by Save As, Overwrite and Save All | "Ended" with the kept edits that are in the saved text, then the row without them. This does not wait for the next comparison, because another program can change the file right after the save. When the user has typed meanwhile, a new entry follows. |
| Undo leads back to the saved text | "Ended". Kept edits on the row stay, as in stage 11: only a save or a discard ends those. When the user undoes them and types something else, the entry about that does not name them (rule 5). |
| **Delete** in the folder panel removes the file | Nothing. The edits stay in their Tab, as before, and come back after a crash: the file is gone, Save As writes it again. |
| After a conflict the text was saved under another name, and the Tab has its file's text again | "Ended" with the kept edits that are in the saved text, once the old document is really gone, then the row. Until then, and when it stays because the user went on typing, nothing. (Today the row loses its kept edits as soon as the copy is saved.) |
| Another window has closed the Tab or its Session, which it can when nothing was changed here since the edits came back | "Ended" |
| **Discard** when a Tab is closed | "Ended" with the kept edits that the user was asked about, then the row goes |
| Discard while a Session is closed | Nothing until all questions are answered. Then "ended" for all its Tabs together, then the Session goes. |
| Discard at Quit | Nothing until Quit has asked everything: the user can still cancel. **This changes stage 11**, where Discard at Quit took kept edits off the row at once. |
| Keep Edits at Quit | An entry that names the kept edits to come as part of its text, then the kept edits on the row, then "ended" |
| Quit has asked everything | "Ended" for all Tabs together, with the kept edits that were discarded; then the rows; then the list is removed; then the working files. What can fail and is no part of this, such as taking the window off the profile's list, comes before it. From the first of these on nothing is written into the list any more, also no last backup and nothing that still waits for a round. When Quit fails after all and the user goes on editing, rule 1 applies again and the Tabs that are still unsaved are backed up at once. |

- When "ended" can not be written for a **close**, the Tab or Session is not closed,
  and the alert says why, as when its row can not be written.
- At **Quit** the working files are removed instead: an entry whose folder is not
  there means nothing.
- When at **Quit** the rows can not be changed, the list stays with its "ended", and
  so does the Instance's folder without the working files. The next start completes
  the rows.
- An entry that failed can be in the list nevertheless. So Quit writes the list anew
  when there was one, and only then says that all has ended.
- After a **save or Undo** it is tried again when the interval is over. The user is not
  told, because no edit is at risk: a crash before that brings back edits that the file
  has already, and ede notices that.
- When a close is refused after "ended", because another window works in the Tab or
  the catalog can not be written, the Tab is backed up again at once (rule 1).

A crash while questions of Quit or Close Session are open brings all edits back that
were not saved or kept by then, also those for which Discard was already chosen.

### When a backup fails

The status row of the Tab says `Unsaved edits are not backed up: No space left on
device (os error 28)`, once for each reason, and Tab details keep it. ede tries
again after the interval, and not sooner. Editing and saving go on. When it works again, the message
goes. The list may use the disk space that ede otherwise leaves free.

A failed sync of a working file, whoever asked for it, makes the files of that
document doubtful: a second sync can succeed without having written anything. The Tab
does not count as backed up until the document has new files. It gets them by
compaction, with its text copied and compared with its line counts. The doubt belongs
to the file and not to its name: when compaction has given a file a second name, a
failed sync under one of them counts for both. Replace All and a refresh copy text as
well, and compare it in the same way.

Working files that are lost while a document sleeps do not end its backup when a backup
does not need them, such as the undo history. ede notices this when it wakes the Tab. It
writes the entry once more, because the user can have typed something after the last one,
and loads the Tab from it, like one after a crash. A Tab that has its kept edits as they
came back has no entry and is loaded from its row. This counts as loading and not as a
failure, so Quit and Save All wait for the Tab and save its edits.

When that entry can not be written, or the newest text is lost too, ede loads what the
last entry or the row has, and the status row adds `Edits made after its last backup are
lost.` What the user has just asked for, such as Save in the question of Quit, stops with
the same sentence, and Save All lists the Tab with it. That is also so later, when a
search had met the Tab first, until the Tab was on screen. So nobody saves older edits
without having been told; to save them is the next decision. When there is no entry
either, nothing is left that could come back.

While the server of such a Tab is away, its edits are safe in the list or on its row, but
the Tab has no text yet that Keep Edits or Save Copy could take. Both say `app.conf is
opened again with its edits when web1 is back`.

## How ede ends

| End | What happens to unsaved edits |
| --- | --- |
| Quit | As the user decided for each file. Nothing is taken over later. |
| The terminal window is closed (SIGHUP), SIGTERM, SIGINT; the terminal is lost | One last backup, then ede ends as before. Held folders and the list stay. |
| ede fails and ends itself (panic, a failed worker) | The same when the documents' owner still answers, else the last backup counts. |
| `kill -9`, out of memory | The last backup counts. |
| Power cut, the computer crashes | The last backup counts. |

**The last backup comes before the end.** Today the end begins with a flag that
stops the editor and every request to the storage, and that cancels a paste. Now the
editor is asked to leave: it carries out all actions that were accepted before, as
usual, and only cuts off a Replace All. Then it makes the last backup, stores the
scratches once more, and only then sets that flag. A key that was still on its way
from the terminal is lost.

This has two seconds. When they are over, ede ends without the last backup, waits 250
ms at most for the rest, in every case and not only with a lost terminal or a Stdin
that is still read, and does not clean up. It keeps its `lease` until the process is
gone, so that nobody takes over a list that a thread may still write. The terminal is
given back first, so that nobody waits for it.

While edits are left behind, or an "ended" that the rows do not have yet, the catalog
stays in the form that ede 0.4.x refuses, so that an old version does not clean them
up.

## Taking over

**Who and when.** Every start of ede, before it shows a Session and before it cleans
up what others left; and every running Instance of the profile, which looks for
others that have ended every two seconds. So when one of two terminal windows is
closed, the other one has the edits a moment later. It is also done in the same lock
period before a Tab or a Session is closed, moved or removed and before kept edits
end, so that nothing goes while edits to it lie elsewhere, and nothing is taken over
twice.

**How**, under the registry lock, for each Instance that has ended (its `lease` is
free) and has a backup list:

1. Read the list. A last record that was still being written was never confirmed and is
   ignored: its end is missing, or reads as zeros from some sector on. Anything else that
   can not be read counts as damaged later (below). A power cut can seldom leave a gap in
   the middle of a long record that was never confirmed. Then ede reports damage where
   nothing is lost.
2. Put the edits on their Tabs' rows as kept edits, and take kept edits off that a
   record says have ended, in one change of the catalog.
3. When that change is confirmed, remove the list, and wait for the disk.
4. Remove everything else of that Instance, **except the folders that a row names**.
   Which these are is found under the lock. They go one by one in the background.

There is a place for every entry (below), so a list is always done as a whole.

The working files are **not moved or copied**. Kept edits have a second form: in
place of two or three files, the entry, with the number of the ended Instance. The
folder stays where it is, in `instances/<id>/work/`, until these kept edits end. The
cleaning at a start spares every folder that a row names, and spares an Instance with
a list completely. A change of the catalog that fails removes no folder; only kept
edits that a **confirmed** change took off a row lose theirs. Who loads such edits
opens all their files under the lock, so that another window can end them meanwhile.

So there is one step that counts, the change of the catalog. When it fails, is not
confirmed, or ede is killed before it, the list is still there and all is done again.
When ede is killed between 2 and 3, the rows have these numbers already, and only the
rest is done. An entry whose folder is not there means nothing. While nothing can be
taken over, ede says once `Unsaved edits of an ede that ended could not be taken
over: REASON. ede tries again.` (the catalog needs the disk space that ede leaves
free; the list and the folders wait as long as it takes).

**Which row.**

| The Tab's row | The edits |
| --- | --- |
| Is there, without kept edits | Go on the row. |
| Has kept edits that are part of this text | Take their place. |
| Has kept edits from this entry | Nothing: it was done before. |
| Has other kept edits; or the Tab is gone or no named file any more | Go on a new Tab for the same file in a new Session `Recovered edits`, see below. |

- Kept edits on a row are never displaced by a text that does not contain them. When
  several Instances are taken over **in the same change** and have edits to the same
  Tab, the newest are put on the row.
- The row's path counts, not that of the entry. When they differ, the file was
  renamed in ede meanwhile, and what is noted about it follows, as for other kept
  edits.

**The Session `Recovered edits`** is made in the same change. There is one for this
computer and one for each target that needs it, and one more for each further text of
the same file, because a Session can not have a file twice. The name of a Session is
unique in the profile, so when it is taken the next one is `Recovered edits (2)`, as
with folder Sessions. Its Tabs are like all Tabs with kept edits: they know their
file and what it was, and Save compares before it writes. The status row says `Other
unsaved edits to app.conf are in the Session Recovered edits`, with the name that it
got.

**A damaged list.** A record whose bytes are wrong is left out, and the others are
taken over. In step 3 the list gets another name and is not removed. The cleaning
spares an Instance with such a file, and nobody takes it over again. ede says once
which folder it is, and that the user can delete it. When unsaved edits that could be
read are in the working files of that folder, it says that the folder has to stay. It does
not count as edits that wait, so ede 0.4.x can open the profile. A list with a newer version number stays as
it is.

## What the user sees

**Kept edits come back as in stage 11**, now also for files on this computer: the
Tab has its `*` from the start, it gets the edits when it is loaded, with the caret
where it was, one Undo leads back to the base, and they stay in the profile until the
user saves or discards them. A second crash before that loses nothing. For a file on a
server they come after Reconnect, and until then Save Copy to This Computer writes
them to a file.

**The first text.** After the start, and in a window that took edits over, the
status row says

- `Restored your unsaved edits to a.txt`
- `Restored your unsaved edits to a.txt and 4 other files`, when the Tab on screen
  is one of them
- `Restored unsaved edits to 5 files`, when it is not
- with `, 3 of them in other Sessions: docs, site @ web1` when that is so. One file
  is named: `Restored your unsaved edits to a.txt in the Session docs`.
- When a file has two texts, which are in two Tabs, it counts Tabs: `Restored your
  unsaved edits to a.txt and those in 1 other Tab`, `Restored unsaved edits in 5 Tabs`.

**Starting ede with the same file again.** `ede a.txt` makes a new Session each time.
After a crash that would show the old text, while the edits lie in the Session of the
run before. So a start shows that Session in place of a new one, with the first named
file in front, when

- it names files of this computer, a Session has kept edits **from a crash** to the
  first of them, and that file is as it was or has the text already; or
- it names a folder of this computer, and a Session of that folder has kept edits
  from a crash.

Files that the Session does not have yet are opened there. When several Sessions
qualify, the one with the newest edits is taken. For this choice a file with the
size and the times that are noted counts as it was, without being read.

In all other cases a start makes a new Session as before, and the status row names
the one with the edits: after Keep Edits at Quit, when the file has another text now
(a program such as `git commit` writes the same file anew each time and wants an
answer to that), with piped Stdin, with `--follow`, and for an address on a server.
What is piped in or followed is the Tab on the screen, also beside named files.

The first named file decides which Session is shown. The status row speaks of all named
files with unsaved edits in other Sessions: `Unsaved edits to b.txt, c.txt are in the
Sessions docs, notes`. Opening a file from inside ede does not look for them; the Sessions
pane lists `2 kept edits`.

**Each Tab** says when it is shown first what became of its file. On this computer
ede compares, as on a server, the contents with the base and where the path leads.
Times and file numbers do not count, because they can change with the disk or a
restored backup:

| The file | Status row | Then |
| --- | --- | --- |
| Is as it was | `Restored your unsaved edits to a.txt` | Save works as usual. |
| Has the text already, because a save was just done | `Your edits to a.txt are already saved` | The Tab has no unsaved changes. |
| Has the text of a save that was under way, and the user had gone on typing | `Restored your unsaved edits to a.txt` | That text is the base. |
| Has another text | `Restored your unsaved edits to a.txt. The file changed on disk meanwhile, so Save will not write over it.` | Save shows the conflict with **Keep Editing**, **Open Saved Version**, **Save As**. |
| Is gone | `Restored your unsaved edits to a.txt. The file is gone, Save As writes it again.` | Save says that the file is gone, with **Save As**. |
| Can not be read, is no file any more, or is a link that leads elsewhere now | `Restored your unsaved edits to a.txt. The file could not be compared (REASON), so Save will not write over it.` | The same conflict, or Save As. |

A start checks the named files before it loads them, and marks a Tab as failed when
its file can not be opened. It does not do that for a Tab with kept edits: this table
applies to it. Of other Tabs in a Session that it shows again it says nothing, also when
a folder was named.

In the last three rows the Tab has stage 11's mark *changed meanwhile*, on this
computer too: the file is not loaded again by itself, not even after Undo, and
closing the Tab asks. A save of a marked file on this computer shows the conflict
above; only on a server it is the warning with **Overwrite** (decision 25: Save on
this computer has no such button).

**When the edits can not be read** (a damaged disk): the Tab opens the file, and says
`The unsaved edits to a.txt could not be read and were left in the profile`, as for
damaged kept edits. ede notices missing and short files, damaged tree pages, bytes
that are no text, and wrong line counts. A letter that the disk changed is not
noticed, as in any file; a check of the whole text at each backup would cost what
this design avoids.

**Closing** a Tab with kept edits that was not loaded yet asks `This Tab has kept
edits that are not saved. Discard them?` with **Discard** and **Cancel**. The close
names the kept edits that the user was asked about. When the row has others by then,
because another window has just taken some over, the Tab stays and the question comes
for those. (Stage 11 left a quarter of a second open there.) Close Session lists
them: `2 Tabs have kept edits that are not saved. Closing discards them.`

**Quit** asks about the Tabs that are loaded, as always. Kept edits of Tabs that were
not shown yet stay kept, and are there at the next start.

**The Sessions pane** says `2 kept edits` for a local Session, too.

**Save All** loads such Tabs and saves them ([stage 11a](11a_save_all.md)). **Find**
and **Replace All** search the text that the Tab has, so they load a Tab with kept
edits first; other Tabs that were not loaded yet are still read from their files.
**Delete** in the folder panel counts kept edits as unsaved edits in its second
question.

**In a window that was open all the time**, a Tab of the file gets the edits from a
crash when nothing was changed in it here, no save and no paste is under way and no key waits: its
document is closed, and it is loaded again like a Tab after the start, at once when
it is on screen, otherwise when it is shown. Its undo history begins anew. A Tab with
changes made here keeps those; closing it asks about the others, as stage 11 says for
edits that another window kept.

A Tab whose text is exactly the kept edits of its row counts as not changed here. So
it **follows its row**: when another window saves or discards these edits, or has
edited them further and ends, the Tab is loaded again and shows what is right then.
Otherwise an older text would stay in it and come back later as a second one. This is
so in every Session of the window, also in one that is not on screen: Quit saves and asks
about its Tabs, too.

**A save that is newer than the edits** changes nothing about them. When one window is
killed with edits to a file and another one has saved the same file after them, the edits
come back into the Tab, and Save compares the file: it was changed meanwhile. The user
sees both and decides.

## Privacy, space, older versions

- **Privacy.** The backup makes no new copy of any text. What is new is that the
  working files of unsaved Tabs stay after a crash until the user has saved or
  discarded the edits. They are protected as before: only the user can read them, in
  the profile. ede has no switch for it: the text is on the disk anyway while ede
  runs, and a crash can not be asked. A disk that must not hold a text needs
  encryption, as for scratches.
- **Disk space.** An entry has some hundred bytes. After a crash the working files of
  a changed Tab stay, which are a copy of the file and the edits. When the Tab is
  loaded, its document has the file and the whole new text beside that, as with kept
  edits so far. So a large file with restored edits can take three times its size
  until they are saved or discarded.
- **Memory.** Some words for each Tab with unsaved edits. Waiting for the disk makes
  ede's memory smaller on Linux, where unwritten working files count as memory.
- **An earlier build of 0.5.0-dev** knows nothing of the list and would clean up
  after a crash of this one. Only who tries such builds can meet that.
- **On the row** the second form is a Tab kind of its own, `6`, so that rows of stage
  11 stay as they are. The folder's name in it is taken only when it is a plain name.
- **ede 0.4.x** refuses a profile in which edits wait to be taken over (only when
  ede 0.5.0 had no room to change the catalog's form at its start it does not, and
  then it leaves the working files where they are), and one with kept edits
  (`Unknown session tab kind`), and changes nothing in it. It can open the profile
  again when they are saved or discarded and 0.5.0 has quit.

## Not included

- The undo history over a crash. One Undo leads back to the file.
- Two saves in a row of which nobody knows the outcome: only the text of the later
  one is known after a crash. The first can be reported as a change by others.
- What was typed after the last backup.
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
| C1 | **A crash loses no backed-up edit.** Type into a local file, wait for the backup, kill, start: the file is unchanged, the Tab has `*`, the text and the caret, one Undo gives the file, Save writes it. The same with an edit by Replace All in 20 Tabs, most of them asleep, over two Sessions. |
| C2 | **On a server.** The same with files on a server: not connected after the start, `2 kept edits`, Save Copy writes the text, Reconnect brings it back. With the file changed on the server: the warning, and Overwrite. After a rename in ede and a kill: as if it had not been renamed. |
| C3 | **Every row of the table of outcomes** for a local file, through a real start with and without its name on the command line, with its text, and what Save does then. No outcome writes to the file without the user. The same size and time with another content counts as changed; another inode and time with the same content does not; a link that leads to an equal file elsewhere is not written through. With a changed file, Undo to the base and a wait: the edits are still there with Redo. |
| C4 | **Discarded stays discarded**, with and without kept edits on the row before: Discard when closing a Tab, when closing a Session, and in a completed Quit, each followed by a kill at every step after it, and by a signal between the end of Quit and that of ede. With the list not writable, Close is refused with the reason, and Quit leaves nothing. With the catalog not writable at Quit, the next start completes it. Closed in one window while another shows the same restored edits, then that one is killed: they do not come back. |
| C5 | **Not decided comes back**, with and without kept edits on the row before. A kill while Quit or Close Session asks its second question, after Discard for the first file: both are back. Discard at Quit, Cancel, kill: back. Quit fails at its last step on a full disk, Cancel, wait, kill: all that is still unsaved is back. A kill at every step of Keep Edits and after it: once, not twice. |
| C6 | **Saved is saved**, with and without kept edits on the row before. A kill at every step of a save, on this computer and on a server, with and without more typing before and meanwhile: the outcome is one of the first three rows of the table, never "changed meanwhile". A save goes on when the backup before it fails; only then it can be. Save As of another name after a conflict, then a kill: the original has no unsaved edits. |
| C7 | **Undo.** To the saved text, then a kill: nothing comes back, or the kept edits that the row had before, also when a close was refused in between. Back to the text of the row's kept edits after more typing, then a kill: that text. |
| C8 | **The closed terminal.** SIGHUP, SIGTERM and SIGINT as soon as the editor has accepted an edit, and during a paste that it has accepted, long before the interval ends: the text is there at the next start. The same with piped Stdin that is still read, with a lost terminal, and with 200 changed Tabs. With a disk that hangs, ede ends after the limit and the backup before is there. Quit leaves no folder of the Instance and no list. |
| C9 | **Power cut.** With every write that was not synced thrown away (recorded with the fault injector: which files were synced before which record), each entry that is on the disk can be read whole. A record that was cut anywhere is ignored, and the one before it counts. |
| C10 | **Working files that move.** A kill before, during and after a compaction, a Replace All and a refresh of a backed-up Tab: the last backup can be read. The same on a file system without hard links (injected). A Tab that sleeps between edit and backup is backed up and stays asleep. One whose undo history is lost while it sleeps comes back with its newest edits, for Quit and Save All too. When these can not be had, the user is told before the older ones are saved. |
| C11 | **Taking over can be interrupted.** A kill at each step of it; a change of the catalog that fails, and one that the disk does not confirm; then another start: every edit is there once, and no folder that is needed was cleaned up. Two starts at the same time: the same. |
| C12 | **A second window.** Two Instances show the same Session, one is killed: within 5 seconds the other has the edits in a Tab without changes, awake, asleep or on screen, and keeps its own in one with changes. Closing the Tab or the Session in it at once, before it has noticed, and just after a third window took the edits over: it asks, or has the edits, and loses none. |
| C13 | **Two texts for one file** from two Instances that are taken over together: the newer in the Tab, the older in the Session Recovered edits, and the status row says where. One after the other: those on the row stay. A Tab or Session that is gone: in Recovered edits, for a server's file on its target. Then one of them is saved or discarded and ede started again: it does not come back. All are taken over also when a Session `Recovered edits` exists already, from the crash before or made by the user, when this computer and a target need one in the same pass, and with three texts for one file. |
| C14 | **Twice.** Restored, more typed, backed up, killed again: the newest text, once. Restored, not changed, killed again; restored, quit without showing it: still there. Restored in two windows, not changed, both killed: once. Restored in two windows, edited further in one, that one killed, then the other: the newest text, once. The same with a save or a discard in the first: nothing comes back, and the second window shows the file. |
| C15 | **Damage.** A changed byte in a record, a missing file in a folder that is there, a cut `tree`, bytes in `text` that are no UTF-8 or change the number of lines, a newer version number: the others are restored, once, also after more starts; the Tab opens its file with the message, nothing is removed. A folder that is gone: no message. |
| C16 | **A failing backup** is told once for each reason, tried again and then right. After a failed sync of a working file, by the backup or by anything else, the Tab does not count as backed up until it has new files. |
| C17 | **Order.** While a round of the backup is held up after looking at a Tab, the user discards, saves or undoes: the entry of that round does not count afterwards. A close that is refused because another window works in the Tab: it is backed up again without another key. |
| C18 | **Cost.** One backup with a file of 1 GiB takes no longer than with one of 1 KiB, and no key waits for it. 2,000 Tabs changed by Replace All are backed up within 10 seconds on the test machine without a key waiting, and a save meanwhile is not held up by them. No backup is written while nothing changes. The limit of 256 MB holds in the existing test with constrained memory. |
| C19 | **Start.** 2,000 backed-up Tabs, killed: the first text shows within 1 second on the test machine, and all have their edits. |
| C20 | **ede 0.4.0** refuses a profile after the crash and one with kept edits, and leaves every byte. After saving and Quit it opens it. |
| C21 | **Private.** Folders 0700 and files 0600 at every place, also with another umask; a link put in the place of a folder or file is not followed. After saving or discarding nothing of the text is left in the profile. |
| C22 | **Random orders.** A random test with a model: edits in several Tabs and Instances, saves, undo, discards, closes, moves between Sessions, renames, sleep, compaction, Quit and Close Session with each answer, kills at any moment, failing writes, other programs changing files, starts. After each start every text that was backed up and not decided is in exactly one Tab, no text that was discarded is anywhere, and no file has changed without a save. |
| C23 | **Find, Replace All, Delete, Save All** with kept edits in Tabs of this computer that were not loaded: matches are those of the text with the edits, Delete asks its second question, Save All saves them. |
| C24 | **The same command again.** A start speaks of the files that it names, and of no others. `ede a.txt`, `ede a.txt b.txt` and `ede FOLDER`, edits, kill, the same command: the Session of before with the edits, no new one. With edits from Keep Edits, with the file changed meanwhile, with a server's address, with piped Stdin or `--follow` beside it, and without edits: a new Session, and in all but the last case the status row names the other. |
| C25 | Terminal tests: type, wait, `kill -9`, start; close the terminal; with a changed file the conflict dialog. |
| Regression | The tests of stages 01, 03, 11 and 11a, and of scratches. The check of stage 01 "no working files left after a crash" now applies to Tabs without unsaved edits. The rule of stage 11 that only files on a server have kept edits, in the audit and in its tests, goes. |

Mutation checks:

- With the entry written before the working files are synced, C9 fails.
- With a folder removed although it is held, C10 fails.
- With text renamed and not linked by compaction, C10 fails.
- With the row removed before "ended" is on the disk, C4 fails.
- With "ended" without the numbers of the kept edits, C4 fails.
- With the list left at the end of Quit, C4 fails. With a backup after it, too.
- With the list removed at Quit although the rows are not done, C4 fails.
- Without "ended" for a Tab that another window closed, C4 fails.
- With an entry in place of "same", C14 fails. Without a Tab that follows its row, too.
- With one fixed name for the Session of recovered edits, C13 fails.
- With discard at Quit ending the backup or the kept edits at once, C5 fails.
- With the entry before Keep Edits left out, C5 fails.
- With the text of a running save left out of the entry, C6 fails.
- With a save that does not wait for its backup, C6 fails.
- With files compared by size and time, C3 fails.
- Without the mark on this computer, C3 fails.
- With the last backup at a signal left out, or after the flag that stops, C8 fails.
- With the cleaning at a start before taking over, or without a look at the rows, C11
  fails.
- With the list removed before the change is confirmed, or folders removed after a
  change that failed, C11 fails.
- With the catalog written in the form of 0.4.0 while edits are left, C20 fails.
- With other kept edits displaced on the row, C13 fails.
- With nothing taken over before a close, or a close that does not name the kept
  edits, C12 fails.
- With an older entry taken after "ended", C17 fails.
- With backups started by edits only and not by comparing, C17 fails.

## Implementation notes and amendments

### Corrections of this specification

- **What the editor still does before it ends.** It was to open, save and ask nothing
  any more once it is asked to leave. Now it carries out every action that it had
  accepted, as usual, and then makes the last backup. An action that was dropped could
  have been the one that a later key depended on, and a save that was asked for may
  still arrive. Only a Replace All that is running is cut off: what it has changed is
  backed up.
- **Scratches when the terminal is closed.** The question was open ("Not included").
  They are stored once more after the last backup, in the same two seconds. It was as
  simple as for files.
- **A rename, a move and new working files** were to be backed up at once. They come with
  the next comparison, after five seconds at the latest: until then the entry before is
  still right. The Tab's row has the new name and session and counts, and the working
  files from before a compaction stay until the disk has the entry about the new ones.
- **Edits that go on a new Tab** have the name that their file has now, when the Tab
  that they were made in is still there. The rule was written down only for edits that
  go on a row. The random test found edits that came back under the name of before a
  rename.
- **"Ended" can be followed by an entry at once.** When the user types on while a saved
  text is written into the list, the new entry takes its place, with the kept edits
  that are part of it.
- ede writes `session` in lower case, so the texts of this stage do, too. A Tab with
  changes of its own says `Other unsaved edits to app.conf are kept with its tab.
  Closing it asks about them`.
- For a file on a server the texts are those of stage 11, also after a crash: `Restored
  your kept edits to app.conf`. The text of the start tells that ede had ended.
- `2 kept edits` stands in the Sessions pane for sessions on this computer and for those
  on a server that are not connected, and not for one that is connected.
- The dialog for a Tab with kept edits has **Save Copy** only for a file on a server.
  On this computer Save As does the same.
- The README has the crash in a section of its own, since it is about files on this
  computer first. The section of stage 11 stays where the servers are.
- Before a file is replaced, `Sync` and `Metadata` of the save are done, and then it
  waits for the backup. It takes no longer this way, because the disk works on both at
  the same time.

From the first review, which looked at the finished code (8 findings of weight and about
20 smaller ones). The text above has what applies now.

- **A damaged last record** was taken for one that was still being written, and its edits
  were left out without a word. The length stands twice in a record now, so that a wrong
  length and a missing end can be told apart.
- **A Tab whose undo history was lost** while it slept lost its edits, although its backup
  had them. It is loaded from the backup now (see also below).
- **A doubt about a file** did not reach its second name in another folder, and Replace
  All and a refresh copied such text without comparing it.
- **"Your edits are already saved"** ended the edits before the disk was sure to have the
  file. Now the file and its folder are synced first.
- **Save As** did not wait for the backup, and the backup ended up to five seconds after a
  save. In between a change by another program brought the saved text back as edits.
- **Quit** waited two seconds for rounds that nobody needed any more, and could leave an
  entry whose write had failed.
- **A Tab in a Session that is not on screen** did not follow its row, so Quit could save
  what another window had discarded.
- **Undone kept edits** were named in the entry about what was typed after them, so a crash
  ended them.
- **A shorter interval** in Settings counted only after the old one had ended.
- **A paste on its way** went into a Tab that was loaded again at that moment.
- **Messages:** a saved Tab said that its edits are not backed up; a start looked for the
  first named file only, spoke of files that nobody had named, and called two texts of one
  file two files; a Tab that stayed open after all said nothing about it.
- **With too many files open** the edits were called damaged and the Tab showed the file.
  Now it says that it could not be opened, and can be tried again.

From the second review, which looked at these corrections (nothing in everyday use, three
rare cases of weight and about ten smaller points):

- **A Tab whose undo history was lost** came back as its last entry had it, without a word
  about what was typed after that. Quit and Save All said meanwhile that its edits are
  lost. Restored edits that were undone in it were named in its next entry.
- **Keep Edits ends undone edits.** The rule did not say so. It stays this way, because it
  is a decision about the text of the Tab, as a save is (rule 5).
- **`ede FOLDER`** opened an alert for every other file of the Session that was gone.
- **Older edits to a named file** were not mentioned when the start told of newer ones in
  the same Session.
- **When the documents can not be asked**, because the storage is busy, ede tried again at
  once and told it each time. Now it waits for the interval.
- **With too many files open** a file of the user could also count as one that can not be
  compared.
- **Tests that could not fail** for the reason they named have a counterpart that does.

From the third review, of that:

- **Quit, Close Tab and Save All** saved the older edits of such a Tab and said `Saved`,
  when the newest ones were lost. They stop now, also when a search had met it before.
- **Undone edits in such a Tab** stayed after a save. They end with it, as in other Tabs.
- **When the documents could not be asked** at that moment, ede forgot that the list has an
  entry, and did not end it with a discard.
- **Restored edits, and typing that could not be backed up:** the Tab failed. It gets the
  restored edits from its row.
- **Keep Edits** said `Storage busy` for a Tab whose server is away.
- **The start** counts piped input and downloads again among what the user has named.

From the tests on a Mac:

- **A crash right after Save As, in a folder that a link leads to** (`/tmp` is one on
  macOS): `ede NAME` showed the saved text and not what was typed after it, which stayed in
  the Session before. The start took the file for another one because of its path. Now it
  compares the texts first, as the Tab does.

### How it is built

- `src/document/left.rs` and `folder.rs`: where the texts of a document are in its
  working files, and how another ede reads them. A `Folder` is owned by the document
  and by everybody who names it, and goes with the last of them. `forget` leaves it on
  the disk.
- `src/recovery/catalog/backup.rs`: the list, with the last record of each Tab in
  memory. What a failed write may have left in the file is `doubtful`: its folders stay
  until a list is written whole.
- `src/editor/backup.rs`: the comparison. For each row there is one state (edits with
  their identity, same, ended, unknown), whether the disk has it, and the last failure.
  Everything that must make a Tab be looked at again sets it to unknown.
- `src/recovery/catalog/registry/takeover.rs`: from the lists to the rows, in one change.
- `src/editor/recovered.rs`: what the user is told, and which session a start shows.
- A Tab with kept edits on its row is never loaded from its file alone: Find, Replace
  All, Save All and the check of the named files at a start use the same test
  (`unread_sources`, `check_startup_files`).

### Not handled

- The numbers of the two seconds and the five seconds are not measured against slow
  network disks.
- **Save As in a Tab whose row has the edits of another window** gives the row its new
  file, and those edits go with it. They come back in the Tab of the new file as changes
  against a file that has changed, so nothing is written over, and one Undo shows what
  they were made from. `ede OLD-NAME` does not find them.
- **Delete says "Unsaved edits will be lost in 1 file"**, as before this stage. They stay in
  their Tab. The text is from the [specification of Delete](../003_folders/04_delete.md)
  and errs on the side of care.
- **Edits that were taken over although the disk did not confirm it** are announced only by
  their Tabs, and not by the text of the start.
- **Edits that were kept at Quit, when that Quit was canceled and the user undid them**,
  still count as part of what is typed afterwards. A save or a discard of that ends them.
- **For a moment after a save** (until the editor has heard of it) a crash still counts the
  file among the restored ones. Its Tab says that the edits are saved already.
- **Two windows that go on typing in the same restored edits** leave two texts after a
  crash of both, the newer one in the Tab and the other one in a Session of its own.
- **Two paths to one file**, one of them through a link, are two files for ede, as before
  this stage. `ede LINK/a.txt` does not lead to the Session with edits to `FOLDER/a.txt`.
  When it takes the edits over, it says where they are.
- **After Save As or a rename in a path with a link**, a crash within five seconds and a
  change by another program, the reason that the Tab gives is `its link leads elsewhere`.
  ede can not tell that from a changed file there. Nothing is written over.

### From the final checks

[Stage 12](12_final_checks.md): what is typed into an untitled Tab while its Save As
runs is backed up at once when the save ends, and the status row does not say that the
scratch is retained while that save is still running.

From the review of the pull request into `main`:

- **An Undo while a save runs is backed up.** It can lead back to the text that the file
  had, so the Tab has no unsaved changes for the moment. The save then puts the other
  text into the file, and a crash took the Undo. While nobody knows what a save did, the
  Tab has something to back up.
- **A damaged list can be in a folder that is still needed.** The message named the
  folder and said that the user can delete it, also when the other edits of the same list
  had been restored from it. Whoever did that lost them.
- **Too many open files are no damage.** When the system refuses to open one more file,
  ede said that the edits cannot be read. Now it tries again later.
- **A copy after a conflict ends the backup at once,** when the Tab has the file's text
  again. It ended with the next comparison, up to five seconds later. A crash before
  that brought the edits back.
- **Save As on a server waits for its backup, too.** There only a save over a file did.
  With a slow profile the new file could have its name before the profile had the text.
  After a crash at that moment ede took its own text there for a change by somebody else.

From the full review:

- **Undo goes past the edits that came back, and Redo returns.** They are one step, and
  nobody noted where the caret was then. Redo of them took the caret of what was typed
  later. It could be behind the end of the text, and then the window answered nothing any
  more. Now the steps without a noted caret are counted. A caret that is outside of the
  text for any other cause comes back into it.
- **Edits in a file above 256 MiB come back.** That is as much as Undo keeps, and the
  step that brings the edits back has the whole text in it. So it was refused, and the
  edits could not be opened. This step may have any size. The next edit keeps what fits:
  then Undo goes back to the edits, and no longer to the file as it was.
- **Discard is about the edits that the user was asked about.** While the question was
  open, or while Quit asked about the next file, the Tab could get the edits that another
  window had left behind in a crash. They ended with the Discard, although nobody had been
  asked about them. Now they stay on the row: a close is refused and asks again, and after
  a Quit the next start has them.
- **A Session whose folder is gone can be shown when it has kept edits.** The status row
  named the Session with the edits, and its row in Sessions did not open: `Restore the
  folder or close the session`. To close it discards them.
- **Text that is piped in is in front of named files.** ede loads only the Tab on the
  screen at the start. With `producer | ede notes.txt` that was the file, and nothing
  said that the text of the pipe was in the Tab beside it.
- **A Save keeps the Tab's undo history.** It takes the edits that came back off their
  row. A look at the list that had begun just before, after a change by another window,
  still had them there. The Tab took them for edits that it does not have, and was opened
  anew.

## Validation record

Status: built, and checked on Linux on 2026-12-30 (Pacific). Two separate reviewers, one
for the data and one for the editor and the screen, looked at it three times, and one of
them a fourth time. First they found 8 faults of weight and about 20 smaller ones, then
three rare ones of weight and about ten smaller ones, and at last gaps in the corrections
for a sleeping Tab whose files are damaged. All of them are corrected or stated
[above](#corrections-of-this-specification). The Linux checks on GitHub passed. The first
run on a Mac found one more fault, in a folder that a link leads to. It is corrected.

### Tests for each check

| Check | Tests |
| --- | --- |
| C1 | `working_files_have_both_texts`, `unsaved_edits_are_back_after_a_crash`, `edits_by_replace_all_are_back_in_every_tab`, `edits_beyond_the_budget_of_undo_come_back`, `kept_edits_beyond_the_budget_of_undo_come_back`, `undo_goes_past_edits_that_came_back`, `edits_without_a_view_are_counted`, `a_caret_outside_of_the_text_comes_back` |
| C2 | `edits_to_a_file_of_a_server_come_back`, `a_file_that_changed_since_the_crash_is_not_written_over`, `a_renamed_file_keeps_its_edits`, `a_start_with_another_path_to_the_file_tells_of_its_edits` |
| C3 | `the_file_on_this_computer_decides_what_the_edits_become`, `the_file_is_compared_before_a_save` |
| C4 | `a_discard_at_quit_is_about_the_text_that_was_asked_about`, `a_discard_at_a_close_is_about_the_text_that_was_asked_about`, `a_close_does_not_end_edits_that_have_just_come`, `edits_discarded_with_their_tab_stay_away`, `a_close_needs_the_list`, `edits_discarded_with_their_session_stay_away`, `discarded_edits_stay_away_when_their_row_does_not_know`, `edits_discarded_at_quit_stay_away`, `a_quit_without_its_rows_is_completed_at_the_next_start`, `a_window_follows_what_becomes_of_the_edits`, `edits_of_a_refused_close_are_backed_up_at_once`, `restored_edits_of_a_lost_tab_end_with_it`, `quit_ends_everything`, `quit_ends_what_may_be_in_the_list` |
| C5 | `undecided_edits_come_back`, `a_quit_that_was_given_up_ends_nothing`, `a_quit_that_failed_backs_up_again`, `a_crash_beside_keep_edits_brings_them_back_once`, `what_is_kept_ends_undone_edits` |
| C6 | `a_save_counts_once_the_disk_has_it`, `the_text_of_a_running_save_is_backed_up`, `the_file_on_this_computer_decides_what_the_edits_become`, `a_save_that_arrived_before_the_crash_is_the_base`, `a_save_waits_for_the_backup`, `a_crash_during_a_save_is_no_change_by_others`, `saved_edits_stay_away`, `edits_saved_as_another_file_stay_away`, `a_save_does_not_depend_on_its_backup`, `a_change_right_after_a_save_brings_nothing_back`, `an_older_look_at_the_list_does_not_bring_saved_edits_back`, `a_crash_during_save_as_is_no_change_by_others`, `a_crash_right_after_save_as_is_no_change_by_others`, `the_text_of_a_save_counts_beside_restored_edits`, `typing_beside_a_save_is_backed_up`, `restored_edits_of_a_lost_tab_end_with_it`, `a_crash_after_a_save_that_was_cut_off_is_no_change_by_others`, `an_undo_during_a_save_is_backed_up`, `edits_saved_as_a_copy_end_with_the_reload`. On a server: `a_save_waits_for_its_backup`, `a_crash_during_a_save_as_is_no_change_by_others` |
| C7 | `edits_that_were_undone_stay_away`, `undone_edits_stay_beside_what_was_typed_then`, `undone_edits_stay_away_when_another_window_closes_their_tab`, `undone_edits_of_a_lost_tab_stay`, `what_is_kept_ends_undone_edits` |
| C8 | `the_end_of_the_terminal_takes_nothing`, `the_end_of_the_terminal_takes_nothing_beside_a_stream`, `the_end_of_the_terminal_takes_nothing_from_many_tabs`, `a_disk_that_hangs_does_not_hold_the_end_up`, `a_quit_leaves_nothing`, `quit_does_not_wait_for_backups_that_nobody_needs`, `edits_stay_when_nobody_has_decided`, `unsaved_edits_come_back_after_the_terminal_was_closed` |
| C9 | `the_disk_gets_everything_in_its_order`, `a_note_that_was_written_in_part_is_left_out` |
| C10 | `working_files_have_both_texts`, `a_compaction_leaves_backed_up_files_alone`, `a_sleeping_document_is_backed_up`, `older_edits_are_not_saved_unasked`, `restored_edits_of_a_lost_tab_stay_without_newer_ones`, `the_newest_edits_of_a_lost_tab_come_back`, `a_lost_tab_says_that_its_newest_edits_are_missing`, `a_lost_tab_comes_back_from_the_files_of_before`, `a_lost_tab_is_saved_from_its_backup`, `restored_edits_of_a_lost_tab_come_from_its_row`, `a_lost_tab_waits_for_its_server` |
| C11 | `two_starts_at_the_same_time_find_the_edits_once`, `edits_go_on_their_row_or_apart_from_it`, `taking_over_can_be_interrupted` |
| C12 | `another_window_takes_the_edits_over`, `a_tab_with_changes_keeps_its_own`, `a_close_right_after_a_crash_asks`, `another_window_cannot_close_what_was_just_typed`, `a_tab_that_receives_a_paste_is_not_loaded_again`, `a_change_comes_after_what_was_left_behind` |
| C13 | `a_second_text_gets_its_own_session`, `edits_to_one_file_are_not_called_two_files`, `edits_go_on_their_row_or_apart_from_it`, `each_text_has_a_place` |
| C14 | `edits_survive_one_crash_after_the_other`, `edits_that_nobody_looked_at_stay`, `edits_that_two_windows_have_come_back_once`, `a_window_follows_what_becomes_of_the_edits`, `a_tab_that_is_not_on_screen_follows_its_row`, `edits_go_on_their_row_or_apart_from_it` |
| C15 | `damaged_working_files_are_not_shown`, `edits_that_can_not_be_opened_for_the_moment_are_not_damaged`, `damaged_edits_are_left_where_they_are`, `a_damaged_note_does_not_take_the_others_with_it`, `a_damaged_list_is_set_aside`, `a_process_with_too_many_files_damages_no_edits`, `a_folder_with_restored_edits_is_not_to_be_deleted`, `a_folder_that_no_tab_needs_can_go` |
| C16 | `files_that_the_disk_may_lack_are_replaced`, `a_refused_file_counts_in_both_folders`, `a_failing_backup_is_told_until_it_works`, `a_saved_tab_does_not_say_that_it_is_not_backed_up`, `a_failing_backup_waits_for_its_time`, `a_failed_sync_is_told_for_its_folder` |
| C17 | `a_decision_comes_after_a_backup_that_is_under_way`, `an_older_note_does_not_count` |
| C18 | `an_idle_window_writes_nothing`, `many_tabs_are_backed_up_and_back`, `a_shorter_interval_is_heard`. In a release build on 4 cores a backup takes 3 to 5 ms with a file of 1 KiB and 4 to 6 ms with one of 1 GiB (`how_long_a_large_file_takes`), and holds the editor up for 2 ms. 2,000 changed Tabs are backed up in 1.0 s, in steps of 9 ms at most, and a save meanwhile takes 21 ms (`how_long_many_tabs_take`) |
| C19 | `many_tabs_are_backed_up_and_back`. With 2,000 Tabs the edits are there 0.07 s after the start |
| C20 | `ede_0_4_refuses_a_profile_with_edits`, `edits_stay_when_nobody_has_decided` |
| C21 | `only_working_files_are_opened`, `what_is_left_is_private` |
| C22 | `edits_in_random_orders`: 1,520 runs with different seeds, the last 240 of them at the final code, no fault. Many processes ran at the same time, for rare moments |
| C23 | `a_tab_that_was_not_shown_is_searched_and_saved_with_its_edits`, `delete_asks_about_kept_edits` |
| C24 | `the_same_command_shows_the_session_with_the_edits`, `another_start_says_where_the_edits_are`, `a_start_checks_only_the_files_that_it_names`, `a_start_tells_about_edits_to_each_named_file`, `a_start_with_a_folder_says_nothing_about_other_files`, `a_start_names_older_edits_beside_newer_ones` |
| C25 | `unsaved_edits_come_back_after_a_crash`, `a_file_that_was_changed_after_the_crash_is_not_overwritten`, `unsaved_edits_come_back_after_the_terminal_was_closed` |

The whole unit test suite passed but for `a_banner_decides_nothing`, a test of the login.
On this machine it fails in whole runs of the code before this stage as well, and passes
alone. All terminal
tests passed, also those with tmux, except `tmux_mouse_copy_reaches_attached_client`,
which GitHub leaves out on Linux too. The new terminal tests passed 21 times beside six
busy programs on four cores. The tests of this stage also passed as an ordinary user, and
with the limit of 256 open files that a shell on a Mac sets.

### Planted faults

| Fault | Tests that failed |
| --- | --- |
| The entry is written before the working files are synced | `the_disk_gets_everything_in_its_order` |
| A folder that an entry names is not held | `a_decision_comes_after_a_backup_that_is_under_way` and 6 more |
| Compaction renames the text of a held folder | `a_compaction_leaves_backed_up_files_alone` |
| The row goes before "ended" is on the disk | `edits_discarded_with_their_tab_stay_away`, `edits_discarded_with_their_session_stay_away`, `edits_in_random_orders` and more |
| "Ended" does not name the kept edits | `discarded_edits_stay_away_when_their_row_does_not_know` |
| The list stays at the end of Quit | `edits_discarded_at_quit_stay_away`, `unsaved_edits_are_back_after_a_crash` |
| Nothing is noted at the end of Quit | `a_quit_without_its_rows_is_completed_at_the_next_start` |
| A backup is made after Quit has asked everything | `edits_discarded_at_quit_stay_away` and 2 more |
| The list goes although the rows are not done | `a_quit_without_its_rows_is_completed_at_the_next_start`, `the_end_of_the_terminal_takes_nothing_from_many_tabs` |
| Nothing is noted for a Tab that another window closed | `undone_edits_stay_away_when_another_window_closes_their_tab` |
| An entry in place of "same" | `edits_that_two_windows_have_come_back_once`, `a_window_follows_what_becomes_of_the_edits` |
| A Tab does not follow its row | `a_window_follows_what_becomes_of_the_edits`, `a_tab_that_is_not_on_screen_follows_its_row` |
| It does not in a Session that is not on screen; a Tab closed elsewhere stays there | `a_tab_that_is_not_on_screen_follows_its_row` |
| One fixed name for the Session of recovered edits | `each_text_has_a_place`, `edits_go_on_their_row_or_apart_from_it` |
| Discard at Quit ends kept edits at once | `undecided_edits_come_back` and 2 more |
| No entry before Keep Edits | `a_crash_beside_keep_edits_brings_them_back_once` |
| The text of a running save is left out | `a_crash_during_a_save_is_no_change_by_others` and 2 more |
| The same for a Save As | `a_crash_right_after_save_as_is_no_change_by_others` |
| A save does not wait for its backup | `a_save_waits_for_the_backup`, `a_crash_during_a_save_is_no_change_by_others` |
| A save does not end its backup at once | `a_change_right_after_a_save_brings_nothing_back` |
| "Same" while a save writes another text | `the_text_of_a_save_counts_beside_restored_edits` |
| "Already saved" before the disk has the file | `a_save_counts_once_the_disk_has_it` |
| Files are compared by size and time | `the_file_on_this_computer_decides_what_the_edits_become`, `the_file_is_compared_before_a_save` and 3 more |
| No mark on this computer when the file has changed | `the_file_on_this_computer_decides_what_the_edits_become` |
| No last backup at a signal; or after the flag that stops | `the_end_of_the_terminal_takes_nothing` and 3 more |
| What still waits is written at the end of Quit | `quit_does_not_wait_for_backups_that_nobody_needs`, which then does not end |
| The cleaning comes before taking over | `a_damaged_list_is_set_aside`, `taking_over_can_be_interrupted` |
| The cleaning does not look at the rows | `a_close_right_after_a_crash_asks` and 51 more |
| The cleaning does not spare a damaged list | `a_damaged_list_is_set_aside` |
| Nothing is taken over at a start | `unsaved_edits_are_back_after_a_crash` and 31 more |
| The list goes before the change is confirmed; folders go after a change that failed | `taking_over_can_be_interrupted` |
| The catalog gets the form of 0.4.0 while edits wait | `ede_0_4_refuses_a_profile_with_edits`, `edits_stay_when_nobody_has_decided` |
| Other kept edits are displaced on the row | `edits_go_on_their_row_or_apart_from_it` and 7 more |
| Nothing is taken over before a close | `a_close_right_after_a_crash_asks`, `a_change_comes_after_what_was_left_behind` |
| A close does not name the kept edits | `a_close_right_after_a_crash_asks`, `kept_edits_follow_their_tab` |
| A close that was refused is not backed up again | `edits_of_a_refused_close_are_backed_up_at_once` |
| An older entry counts after "ended" | `an_older_note_does_not_count`, `a_decision_comes_after_a_backup_that_is_under_way` |
| Only the Tab on screen is compared, as if edits were what starts a backup | `edits_by_replace_all_are_back_in_every_tab` and 4 more |
| A new interval waits for the end of the old one | `a_shorter_interval_is_heard` |
| A backup that failed is tried again at once | `a_failing_backup_waits_for_its_time` |
| Edits get the name of before a rename | `edits_follow_a_rename` |
| Undone kept edits are named in the entry about what was typed then | `undone_edits_stay_beside_what_was_typed_then` |
| A damaged last record counts as one that was being written | `a_damaged_note_does_not_take_the_others_with_it` |
| Quit ends although an entry that failed can be in the list | `quit_ends_what_may_be_in_the_list` |
| A folder whose sync failed counts as named | `a_failed_sync_is_told_for_its_folder` |
| A doubt does not reach the second name of a file | `a_refused_file_counts_in_both_folders` |
| Doubtful text is copied without a look | `files_that_the_disk_may_lack_are_replaced` |
| A Tab whose history is lost is not loaded from its backup | `a_tab_whose_history_is_lost_comes_back_from_its_backup` |
| Too many open files count as damage | `edits_that_can_not_be_opened_for_the_moment_are_not_damaged` |
| A Tab that receives a paste is loaded again | `a_tab_that_receives_a_paste_is_not_loaded_again` |
| A start checks the files of all Tabs in the Session | `a_start_checks_only_the_files_that_it_names` |
| It looks for the edits to the first named file only | `a_start_tells_about_edits_to_each_named_file` |
| Two texts of one file are called two files | `edits_to_one_file_are_not_called_two_files` |
| A sleeping Tab whose history is lost gets no last backup | `the_newest_edits_of_a_lost_tab_come_back` and 4 more |
| Its older edits come back without a word | `a_lost_tab_says_that_its_newest_edits_are_missing`, `older_edits_are_not_saved_unasked` |
| They count as lost while it is loaded | `a_lost_tab_is_saved_from_its_backup` |
| Its restored edits are not taken from its row | `restored_edits_of_a_lost_tab_come_from_its_row` |
| It forgets which kept edits are part of its text; or names undone ones again | `restored_edits_of_a_lost_tab_end_with_it`; `undone_edits_of_a_lost_tab_stay` |
| The last good entry goes for one that can not be read | `a_lost_tab_comes_back_from_the_files_of_before` |
| A failed Save As stays noted as running | `the_text_of_a_running_save_is_backed_up` |
| A save ends newer edits, too | `typing_beside_a_save_is_backed_up` |
| A start with a folder checks all files of the Session | `a_start_with_a_folder_says_nothing_about_other_files` |
| Older edits are not named beside newer ones in the same Session | `a_start_names_older_edits_beside_newer_ones` |
| With too many files open the user's file counts as one that can not be compared | `a_save_counts_once_the_disk_has_it` |
| Older edits are saved without a word | `older_edits_are_not_saved_unasked` |
| A save is refused although the user has seen it | `older_edits_are_not_saved_unasked` |
| Edits undone after the Tab came back count as part of its text; undone ones are named, or forgotten | `undone_edits_of_a_lost_tab_stay` |
| Restored edits are left out when the newer ones are lost | `restored_edits_of_a_lost_tab_stay_without_newer_ones` |
| Keep Edits says `Storage busy` | `a_lost_tab_waits_for_its_server` |
| Piped input does not count as named by the user | `a_start_is_about_what_the_user_has_named` |
| A start gives up on a path with a link before it compares the texts | `a_crash_right_after_save_as_is_no_change_by_others` |

### Before the design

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
