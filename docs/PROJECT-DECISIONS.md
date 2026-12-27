# Keep editorial decisions across chats

Save a local project, then type one command at a time in its chat box.
A new chat gets the current decisions with its first request. A suggestion
in chat stays a suggestion until you record it.

## Record a choice

Suppose the cut opens with a turnover. The viewer needs to see the pass
before the commentary explains what went wrong.

```text
/decisions goal Show the turnover before explaining it
/decisions style Use sentence case for player names
/decisions choice Keep the pause after the defender looks back
/decisions avoid Freeze the first touch | The freeze hid the pass
/decisions choice Cut as soon as the pass leaves frame
```

Type `/decisions` to see the current list. Each entry has an ID and a
version. In this example, `d5.1` is the first version of the fifth entry.
You can keep one goal at a time.

## Change your mind

```text
/decisions revise d5.1 Hold on the receiver | Show who caught the pass
/decisions revise d5.2 Hold for six frames | Match the whistle
/decisions history d5
/decisions retire d5.3 | The next shot already shows the catch
```

Use the latest version when you revise or retire a choice. The earlier
versions and reasons remain in history. The freeze frame stays ruled out
until you retire its own entry. Use `avoid` for an alternative you want
future chats to remember.

The history of `d5` shows the six-frame hold and the two cuts it replaced.

![Three versions of the cut, with the latest first](assets/decision-history.png)

Use `/decisions history` for all entries, newest first. To skip the eight
newest events use `/decisions history 8`, or `/decisions history d5 8`
for just the fifth entry. History records the time and whether an edit
came from the composer or the terminal. It cannot identify who typed it.

Each command takes one line. Separate a reason with `|`. A reason is
required for `avoid`, `revise` and `retire`. Text and reason each fit in
256 UTF-8 bytes. The current list must fit in 4 KiB of JSON. The history
holds up to 256 events and reserves room to retire every active entry.

## Work from the terminal

Close the project in the editor first. Run `kinewright decisions --help`
for the command list. Quote commands that contain a pipe.

```sh
kinewright decisions turnover.kinewright
kinewright decisions turnover.kinewright history d5
kinewright decisions turnover.kinewright 'style Use the home team colours'
```

Review the change in an interactive terminal. Type `yes` to confirm or
press Ctrl-C to cancel. While the editor holds the project lock, use
the chat box.

## Save, copy and recover

Each project needs its own base name. For example, `turnover.json` and
`turnover.kinewright` share a lock and decision file in the same folder.
If an unreadable recovery notice could belong to either project, the
terminal leaves it in place. Open the intended project in the editor.

Decisions are saved immediately in `turnover.kinewright-decisions.jsonl`
beside `turnover.kinewright`. Undo, Redo and branch merges affect the
edit independently. Save As gives the copy its own decision history.
If the destination already has a decision file, Kinewright preserves
that file and reports that decisions are unavailable. Check the save
message before removing the original.

Keep both files together when backing up a project. A restored copy,
a replaced project or a change to the filesystem identity can detach
the log. Inspect the history before reattaching an intact log.

```sh
kinewright decisions turnover.kinewright reattach
```

A damaged log stays untouched. Restore a known good backup to recover
its history. Reclaiming a stale project lock can leave a warning in
the file even when there are no editorial decisions.

## What a chat can see

Each local request includes the active choices as quoted editorial data.
When you retire the last one, the next request in a chat that received
those choices clears the list. Later requests omit it until you record
another choice.
The agent can look up earlier reasons with `get_project_decisions`.
The Kinewright agent tools provide read access only. A harness with
separate shell or file access may still be able to change local files.
Recorded text grants no permission to run tools or approve an edit.

Codex and Copilot replay earlier requests. If a long chat runs out of
room for a request and its decisions, start a new chat. It gets the
current list, including any alternatives you still want to avoid.

Studio, task workers and the investigator do not receive this local
history.

After a crash, Restore keeps decisions out of chat until you save. Saving
back to the original project preserves its history if the files still
match. Saving the recovered edit under a new name leaves that history
with the original. If the original is already open, save the recovered
copy under its own name and reopen it before recording decisions.
