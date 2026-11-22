---
name: flambe-issues
description: How Flambé's bugs, features, open design questions and roadmap are tracked, which is on GitHub. Use this whenever the conversation turns to a bug (reporting, filing, triaging, reproducing, fixing or closing one, the user describing broken behaviour like "it hangs" or "this is wrong", or you confirming a defect while working), a feature request or idea, an open design question, a spike, a milestone (M3, M4, launch mode, M5), the roadmap or the plan, or "what's next", "what's left" and "what should we work on". Also use it before starting a piece of planned work, when work turns up something that should be tracked, and for a commit or PR that closes an issue. Use it even if the user never says "issue", "GitHub" or "roadmap".
---

# Flambé issues and roadmap

**GitHub is the source of truth** for what is planned and what is open: bugs, features,
spikes, open design questions and the roadmap. There are two places, both managed with
`gh`:

- the **issue tracker** of the upstream repository (the `origin` remote,
  `BenLeadbetter/flambe`);
- the **Flambé Roadmap** project (`gh project view 1 --owner BenLeadbetter`,
  https://github.com/users/BenLeadbetter/projects/1), which holds every issue.

Don't keep lists of bugs, features, to-dos or open questions in the repo, in memory, or
in code comments. The repo has no plan file. A `TODO:` or `FIXME:` in the code can point at an
issue (`issue #23`), but the issue is the record.

What is _not_ on GitHub: the design itself is in `docs/design.md`, and what each
finished milestone built and measured is in the rest of `docs/`.

## How it is organised

| Label         | What it is for                                                      |
| ------------- | ------------------------------------------------------------------- |
| `bug`         | Something that is broken, confirmed by a reproduction               |
| `enhancement` | A feature, or a change to one                                       |
| `spike`       | A timeboxed investigation that ends in a write-up under `docs/`     |
| `question`    | An open design question; its answer is recorded in `docs/design.md` |
| `chore`       | Housekeeping with no change in behaviour                            |

- **Milestones group.** `M3 — App and TUI`, `M4 — Close the loop`, `Launch mode` and
  `M5 — Sharpening` say which stage of the design an issue belongs to
  (`docs/design.md` §6 says what each stage is). No milestone means a deferred idea or
  a chore.
- **The project's Status orders.** `Todo`, `In Progress`, `Done`.

## Reading it

- What is left in a milestone: `gh issue list --milestone "M4 — Close the loop"`.
- Everything, with status: `gh project item-list 1 --owner BenLeadbetter --limit 100`.
- Open design questions: `gh issue list --label question`.
- Before starting a piece of work, find its issue and read the whole thread
  (`gh issue view N --comments`). The issue body holds the intent and the constraints
  for the work.
- For "what's next", answer from the tracker, not from memory or the docs.

The project commands need the `project` token scope. If `gh` refuses, ask the user to
run `gh auth refresh -s project`.

## Filing

- **Search first**, open and closed (`gh issue list --state all --search …`), so you
  don't file a duplicate. Comment on an existing issue rather than opening a second one.
- **Bugs: only confirmed ones.** That means the user reported it, or you reproduced it.
  Don't file a hunch. Say what happens, what should happen, and how to reproduce it.
- **Features and questions** say what and why, what has to be true underneath, and what
  "done" looks like. Write the body so it stands alone.
- **Check the thesis.** A request that amounts to "instrument everything and aggregate",
  or that brings sampled stacks back into a view, is off-thesis. Say so to the user
  rather than filing it as ordinary work.
- Give every issue one label and, if it belongs to a stage, a milestone. Then put it on
  the project: `gh project item-add 1 --owner BenLeadbetter --url <issue url>`.

## Working an issue

- A commit or PR references its issue (`Fixes #N`) so that merging closes it.
- A **spike** ends in a write-up under `docs/`, linked from the issue before it closes.
- A **question** is closed by recording the answer in the issue and in `docs/design.md`
  §9 (and wherever the design it settles is described).
- Work that turns up something new, such as a bug you can't fix now, a follow-up or a
  question, becomes an issue, not a note in a doc.
- When a milestone's last issue closes, update the milestone's write-up in `docs/`.

## Ask first

Creating, editing, commenting on and closing issues, and changing milestones or the
project, are outward-facing. Do them when the user asks, or confirm with them first.
