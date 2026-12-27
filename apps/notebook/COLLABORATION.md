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
| Results | Each page runs the cells itself. A cell runs for everyone when whoever edited it commits it. |
| Merging | A text CRDT per block. Changes to blocks are small operations the server orders; the last wins. |
| The CRDT | Circular's, moved to `libs/metor-text`. Circular may switch to it later. |
| Server | metor-db holds the live copy, relays and logs edits, and writes the `.notebook.py` file. |
| Saving | By itself, as before. No drafts. |
| Presence | Carets and selections, people in the header (a click scrolls to them), live drags. |
| Offline | Editing goes on in the open page and merges on return. Closing the page then warns first. |
| Undo | Only your own typing and block changes. |
| Deleted under you | The block goes, with a message that has a Restore button. |
| Notebook renamed or deleted | A rename carries everyone along. After a delete, others keep what they see and can save it. |
| History | A snapshot is stored when a session ends. A way to view them comes later. |
| Outside edits | A whole-file save sent to metor-db merges into the live copy. A file changed on disk is read when nobody has it open. |

## The shared document (`libs/metor-notebook-doc`)

A live notebook is a sequence of operations, which the server numbers:

- **`Edit`**: a change to blocks, as the app makes now (insert, remove, move, name, refresh,
  config, source, range), but without `SetText`.
- **`Text { cell, op }`**: a `metor_text::Op` in one block's text.
- **`Commit { cell, version }`**: run the cell with its text as of `version`. Everyone runs the
  same text, even if someone has typed more since.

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

## metor-db

- **Joining.** A client keeps one connection open per notebook. It sends its name, and gets the
  document, a replica number, a color and who else is there. Then operations and presence flow
  both ways. A new feature bit says that a server can do this; with an older one, the app works
  as it does today.
- **The log.** Operations are appended to `<name>.notebook.ops` before they are relayed, so an
  edit others have seen survives a crash. A restarted server reads the log over the file.
- **The file** is written about two seconds after the last change and when the last person
  leaves. The log is then removed.
- **Snapshots.** When a session that changed something ends, the text it began with is kept in
  `<name>.notebook.history/`, named by time.
- **`PutNotebook`** on a live notebook is compared with the text it says it replaces, and the
  difference joins as edits by nobody in particular (`metor_text::BASE`).
- **`MoveNotebook`** tells everyone in the notebook where it went.

## Reconnecting

A client sends the session it was in and the last number it saw. In the same session it gets what
it missed, and sends its unconfirmed operations again; the server drops those it has. In a new
session, after everyone had left, the client compares its text with the one it last had confirmed,
and makes its changes again on the new document.

## What people see

- **Carets and selections** in blocks being typed in, in their owner's color, with a name for three
  seconds after they type. `metor_gpui::Editor` draws these already.
- **People** as colored markers in the header, beside the server's name.
- **Drags**: a block someone else drags is faint, with the gap where it would land.
- **State**: "Offline" in the header while unconnected.

Presence is relayed and never stored.

## Filled in

- Typing is sent in batches every 50 ms, and someone silent for 45 s has left, as in circular.
- A panel's settings are shared as one value: if two people change one plot at once, the last wins.
- Scrolling, selected blocks and folded menus are not shared.
- Notebooks opened from a file in the desktop app stay single-user.
- Everyone who can reach the server can edit, as they can now.
- Opening a notebook someone is in runs its committed text, not what is half typed.

## Steps

1. The crates: `metor-text` with its tests, and `metor-notebook-doc` out of the app.
2. The shared document: operations, unconfirmed changes, own undo, and a test that random edits
   by several people in any order converge.
3. metor-db: sessions, the log, the file, snapshots, and merging whole-file saves.
4. The app on top of it, in place of saving the file itself, with reconnecting.
5. Presence: carets, people, drags, and the messages about deleted blocks and notebooks.
6. Two pages side by side in the browser, with dropped connections and a restarted server.
