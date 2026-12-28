# Editing a notebook together

Several people can have one notebook open and edit it at once. This follows circular's live
documents (its `plans/13-live-editing.md`), changed where a notebook differs from one text.
The choices under "Settled" are the user's, made on 2026-12-27. Those under "Filled in" were
made while writing this and can still change.

## Settled

| Question | Choice |
|---|---|
| Who is who | Anonymous: a made-up name and a color per visit, nothing stored. Sign-in is later, larger work. |
| Shared | Text, blocks, layout, names, settings and the time range. |
| Results | Whoever commits a cell runs it, with those that use it, and stores the result. Everyone else shows that, with who ran it and when. |
| Opening a notebook | Shows the stored results. Only cells that never ran are run. |
| Repeating queries | Each page repeats them for itself, and stores nothing. |
| Merging | A text CRDT per block. Changes to blocks are small operations the server orders; the last wins. |
| The CRDT | Circular's, moved to `libs/metor-text`. Circular may switch to it later. |
| Server | metor-db is unchanged and knows nothing of notebooks. Everything is messages in its log, and its order is the order of edits. |
| Saving | By itself, as before. No drafts. |
| Presence | Carets and selections, people in the header (a click scrolls to them), live drags. |
| Offline | Editing goes on in the open page and merges on return. Closing the page then warns first. |
| Undo | Only your own typing and block changes. |
| Deleted under you | The block goes, with a message that has a Restore button. |
| Notebook renamed or deleted | A rename carries everyone along. After a delete, others keep what they see and can save it. |
| History | The log keeps every edit. A way to view old versions comes later. |
| Files | Notebooks are not kept as files on the server. The Python file is what a notebook is downloaded as, and what the desktop app opens. |

## The shared document (`libs/metor-notebook-doc`)

A live notebook is a sequence of operations, in the order the log has them:

- **`Edit`**: a change to blocks (insert, remove, move, name, refresh, config, source, range).
- **`Text { cell, op }`**: a `metor_text::Op` in one block's text.
- **`Commit { cell, version }`**: the cell is its text as of `version` from now on. Whoever commits
  it runs that text, even if someone has typed more since.

**Blocks converge by order.** The server's order is the only one. A client shows the
document the server has confirmed with its own unconfirmed operations made again on top, so its
changes appear at once and end up where everyone else's do. An edit to a block that is gone does
nothing, as `Document::apply` has it already.

**Text converges by the CRDT**, in whatever order operations arrive. A removed block keeps its text
until the session ends, so restoring it brings back what was typed in it meanwhile.

**Undoing a block change** makes the opposite change to the blocks the step touched, rather than
going back to an old layout as the app does now, which would undo other people's changes too.

**Renaming a query** is a `SetName` and text edits in the cells that use it, sent as one batch so
that nobody runs half of it.

## In metor-db's message log

metor-db stores a message under any id it doesn't know, in the order messages arrive from all
connections, and streams it to everyone who asks. So the log decides the order, and there is no
host: every page reads the same log and applies the same rules.

- **One log per notebook**, under a random 8-byte id, and **one catalog log** that says which
  notebooks there are: made, renamed, deleted and restored.
- **Joining** is a message. A person's replica number is its place among the joins, so nobody
  hands numbers out. The first edit waits for that one round trip.
- **Reading** (`feed.rs`). `SyncMsgs` streams new messages without skipping any, on a connection
  of the notebook's own. It asks for them from storage (`MsgSource::Storage`), and so does the
  page's mirror, so a page that stops reading, as on a laptop that sleeps, holds up nobody. The
  first one of a log is stored by the time it is sent, so the history that `GetMsgs` then gives
  reaches it. Each message says its connection and number, which tells
  what is in both. `MsgStream` doesn't do: it skips messages under load.
- **Refusing.** A batch out of turn, or one no client would make, is skipped by everyone alike,
  by the rules in `metor_notebook_doc::log`.
- **New logs.** Opening a notebook replays its log. After 20,000 batches a page puts the whole
  notebook in a new log and ends the old one, which counts only if no edit came in between.
  Everyone goes on in the new one, with what they had not sent. What was typed but not run counts
  as run there.
- **Size.** Larger entries are sent in parts, waiting for each to come back: a log that takes in
  more than 1 MB faster than it is read refuses the rest.
- **Times.** A message moves the db's newest time, which others take for now, so messages carry the
  newest time there was. The real one is inside, and order comes from the log alone.

Tried on 2026-12-27 on a real server: 8 connections wrote 2,400 messages at once, and three
readers and the history all had the same order. A small message took under a millisecond on one
machine, and the log was whole after opening a copy of the files, taken without flushing.

## Results (`metor_notebook_doc::results`, and `kept.rs` and `shelf.rs` in `libs/metor-notebook-core`)

A result is up to 200,000 rows, so it is stored apart from the notebook's log:

- **Pieces.** Its rows are split into Arrow batches of at most 200 KB, one message each, in a log
  found from the notebook's id. A piece is known by a hash of its bytes, so rows that are the same
  as before aren't stored again.
- **`Ran`**, in the notebook's log, says which cell ran, who ran it, when, how long it took, and
  which pieces the result is in. It is written once those have come back from the server, so what
  it names is there. A cell's last `Ran` in the log is the one that counts. A new log starts with them.
- **Loading.** A page asks for the first piece of each table, and for the rest when a plot or
  Python needs them or someone scrolls there. Pieces are found by their times in the log, which
  count up by one. People who store at once can get theirs a little out of order, which
  metor-db's search by time doesn't allow for, so one that isn't found is looked for more widely.
- **Out of date.** `Ran` has a hash of what the result depends on: the text, the queries it uses,
  and the time range as it is written. If that is another now, the cell says so.
- **Failures.** An error in a query is a result like any other. That the server couldn't be
  reached is not: it isn't stored, and the query runs again once the server is back.
- **The time range** has to rest for a second before what ran for it is stored.

What this gives up:

- **Nothing is ever erased.** A deleted notebook is only marked so.
- **Every result stays**, at up to some 8 MB for the largest, unless its rows are ones stored before.
- **Every page is sent every new piece**, needed or not, and its mirror keeps it in memory. A general
  choice of which logs `SyncMsgs` sends would end that. Put off by the user.
- **Presence is stored too**, since every message is: some 80 bytes each. That is
  3 MB for each hour that someone's caret keeps moving, and half a MB for each day that a page is
  open and seen.
- **A page gets all message logs twice**, those of telemetry too: for its mirror and for notebooks.
- **A client that reads messages from the ring and hangs**, as metor-panel may, while a log takes in
  1 MB makes the db refuse more until it is gone. Notebook pages read from storage and don't cause
  this. They keep what was refused and send it again.
- **A db that mirrors another** has only the messages since it connected, so notebooks are opened
  on the db they were made on.

If any of these comes to matter, the answer is a general feature of message logs, such as how
long one is kept or streaming a single one in full, and not one for notebooks.

## Reconnecting

A page asks for what it missed and sends its unconfirmed batches again. Those that did arrive are
known by their number and skipped.

## Without a window (`libs/metor-notebook-core`)

All of a notebook that needs no window is in a crate of its own, so that a program can take part in
one as a page does. `Peer` shares a notebook: it joins, sends, reads, stores results and says who is
there. The page draws what comes of that. A `Guest` has a `Peer` too, and a thread to run it on:

- It replaces text that a cell has exactly once, adds, moves and deletes blocks, and undoes only
  what it did itself.
- What it types runs when it says so. Blocks it adds, moves or deletes run what they change
  something for at once, as on a page.
- It runs SQL on the server and Python in its own process, and stores what they leave.
- It reads what others stored. A result knows whether it is out of date, as after Python that
  doesn't compile.
- Its time range ends where the telemetry does. It asks for the first and last sample of each
  component, since the time the server was last updated counts messages, and so the notebook's own.
- An agent's visitor number begins with `a6e7`. What it is called is an entry in the notebook's log
  (`Named`), so that what it ran still says so once it is gone. A new log starts with the names of
  those whose results it has. "(agent)" is added wherever the name is shown, and a number if two
  with one name are there at once. Its caret goes ten seconds after it last typed.

People's own agents get there through `apps/notebook-mcp`, an MCP server that has a `Guest` in each
notebook its agent uses.

The time ranges that people write are read by `libs/metor-time`, which came out of metor-panel.

## What people see

- **Carets and selections** in blocks being typed in, in their owner's color, with a name for three
  seconds after they type. `metor_gpui::Editor` draws these already.
- **People** as colored markers in the header, beside the server's name, with this page's own last.
  They show once there is someone else. A click scrolls to where someone is, or last was.
- **Drags**: a block someone else drags is faint, with the gap where it would land.
- **State**: "Offline" in the header while unconnected.

Presence (`metor_notebook_doc::presence`) has a log of its own, found from the notebook's. Every
message says all there is to know of one person, so one that is lost doesn't matter, and nobody
reads the history. A page greets the others when it comes, and they answer with what they do. It
skips all that came before its greeting, since the log begins with a message of any age.

Carets are anchors in the text and not offsets, so they stay right while others type. One that
points into text that hasn't come yet waits for it.

The db may refuse a message, as when a client that reads from the ring hangs. For presence that
loses it and stops nothing else, as these are sent under a request number of their own.

## Filled in

- Each change is sent as it is made, and a caret at most ten times a second. Who is there
  says so every 15 s, and someone silent for 45 s has left, as in circular.
- A page that is closed, or behind another tab, says that it left. It comes back when it is seen.
- Of two people with one color, whoever came last takes another while there is one of the eight.
- A panel's settings are shared as one value: if two people change one plot at once, the last wins.
- Scrolling, selected blocks and folded menus are not shared.
- Notebooks opened from a file in the desktop app stay single-user.
- Everyone who can reach the server can edit, as they can now.
- Opening a notebook someone is in shows its committed cells' results, not those of half-typed text.

## Steps

1. The crates: `metor-text` with its tests, and `metor-notebook-doc` out of the app. Done.
2. The shared document (`metor_notebook_doc::live`): operations, unconfirmed changes, own undo,
   and a test that random edits by several people in any order converge. Done.
3. Done: the log in place of the server: catalog, joins, new logs and reading, and removing what
   metor-db has for notebooks (`notebooks.rs`, its messages and feature bit).
4. Done: the app on top of it, in place of saving the file itself, with reconnecting.
5. Done: presence: carets, people, drags, and the messages about deleted blocks and notebooks.
6. Done: stored results.
7. Done: a guest without a window, and the MCP server for people's own agents.
8. Two pages side by side in the browser, with dropped connections and a restarted server.
