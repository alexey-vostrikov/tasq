# Working with this tracker

The procedure for an agent connected to `tasq` over MCP. Read once at the start of a session; single
steps are revisited as the work goes.

## Take work

```
tasq_next                     # what to pick: your project, open, no live blockers or leases
tasq_claim {ref}              # a one-hour lease; the node becomes in_progress at once
```

`tasq_claim` returns a `token`. While the lease is live nobody else can take the node; a dead session
releases it by itself after the hour.

**`status: in_progress` without a lease is refused** with `LEASE_REQUIRED`. The work cannot simply be
declared in progress — it is claimed first. The converse also holds: after a claim the node is already
`in_progress`, so there is no need to set it again.

## Work

Renew long work (`make all` in a container takes eight minutes, and there are often three runs) with
`tasq_renew {token}` before the term runs out. Renewal after expiry is impossible — there is no lease
left.

Resources that cannot be shared (a file, a directory, a port) are taken together with the lease:
`tasq_claim {ref, reserve: ["src/api"]}`. A taken resource names its holder.

## Close

```
tasq_release {token, outcome: "completed", comment: "…"}   # closes, drops the lease, records the outcome
```

The outcome of the work goes to `comment`, not to the node description: the description is the
statement of the task (what was asked and by what sign it counts as done), and rewriting it in the past
tense leaves the next pass without a statement. The comment is written by the very call that closes the
work; a separate `comment_add` afterwards gets forgotten and the node is already closed.

A decision that affects the project goes to a comment on the node it touches, opening with its kind:
`[decision] …`, `[blocker] …`, `[meeting] …`. Notes as a separate entity are gone (schema v15): the
kind lives in the prefix, so search still finds "the decision" without a second table.

The outcome is not optional: `completed` — the work is done, `failed` — it did not work out, `released`
— do not close, hand it back to whoever picks it up next (that is the default).

**`release` without an outcome rolls the node back to the status it had before the claim and resets its
progress.** That is where the old advice "close through `node_update` and never call `release`" came
from — it treated the symptom. With `outcome: "completed"` the same call closes the node and drops the
lease; `node_update` is needed for the status neither at the start nor at the end.

If the node is already closed and the lease still hangs, calling `tasq_release` with
`outcome: "completed"` again is safe: the status stays `done`.

There is no transition from `idea` or `todo` to `done` — only through `in_progress`, that is, through a
lease. `force` does not lift the transition matrix.

**Having closed one task, claim the next before writing anything up.** The commonest failure is not
forgetting the lease at the start but walking on after a close: comments get written, the work goes on,
and the board stays empty — so the owner asks why nothing is being done. A comment says what was
checked; it does not say the node was taken into work. Right after `tasq_release`, claim the next node
(or ask `tasq_next` which one), and write the prose afterwards.

Repeating `in_progress` on a node that already is in progress is harmless and needs no token: the
status does not change, so nothing is claimed. Only a real transition into work requires the lease.

## Leave a trace

The comment is the only place where "what was checked and against what" survives: it outlives the
session, the text of an answer does not. Put into the comment the command and its output, commits by
hash, and explicitly what was NOT checked. A closed task without such a comment is indistinguishable, a
month later, from one closed "so it stops hanging".

Write it with the call that closes the work (`tasq_release` with `comment`) — then a task cannot close
without a trace. A separate `comment_add` is needed only when the outcome is written later: into a task
closed by someone else, or when the check outlasted the closing.

What goes where:

| what | where |
| --- | --- |
| outcome of the work, checks, commits | comment (at closing) |
| a decision that affects the project | comment on the node, prefixed `[decision]` |
| what to hand to the next holder | `checkpoint` on `release` |
| the statement of the task | description (`--desc`), not a journal |

## Create a task

```
node_create {title, parent, description, priority, weight, estimated_hours}
```

- The kind follows the depth: under an epic it is a task, at depth 3 and below a subtask. `subtask` at
  depth 2 is refused.
- In `description` write the BOUNDARY of the work and a checkable outcome, not a retelling of the title:
  by the description the next pass takes the task without reconstructing the intent.
- `estimated_hours` is set on creation and can be changed later through `node_update`.

## Blockers

`tasq_link {from, to, kind: "blocks"}`: `from` waits for `to`. A blocked node is not offered for claim,
and an attempt to close it answers `UNMET_PREREQUISITES` naming the holder.

**`blocked` is an edge, not a status:** a node may have `status: idea` and `effective_status: blocked`.
Look for the reason in `node_get` → `blocked_by` (or `tasq show` → the "blocked by" line) instead of
guessing from the status. A task "blocked without a reason" is a node with an edge nobody wrote about;
writing the reason down costs less than sorting it out later.

## What to read before planning

- `tasq_context {ref}` — the node with its children, parent and blockers; `ref` is required.
- `tasq_dashboard` — one project or all of them; `project` is required.
- `tasq_stats` — how many calls, failures and retries over a window (observability, not tasks).
- `activity_log {entity, action}` — what was happening; `entity` tells a node from a comment.

## What not to do

- Do not raise a status by hand for the look of the board: `in_progress` means "taken into work", and a
  lease guards it for a reason.
- Do not close an epic by the count of closed subtasks. The counter says "all done" also when a subtask
  was closed for an unrelated reason; check the acceptance.
- Do not start work without checking the PREMISE of the task against the code: the board accumulates
  tasks whose condition was already met by another step.
- Do not keep a parent `in_progress` forever when it turned out to be a barrier: create a separate node
  under the barrier and close the parent.
