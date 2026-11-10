---
name: bugs
description: How Flambé bugs are tracked. Use this whenever the conversation turns to a Flambé bug, whether an existing one or a newly confirmed one. That covers reporting, filing, listing, looking up, triaging, reproducing, fixing or closing a bug, the user describing broken behaviour ("it hangs", "it crashes", "this is wrong"), you confirming a defect while working, or a commit or PR that fixes one. Use it even if the user never says "issue" or "GitHub".
---

# Flambé bugs

Flambé's bugs live in the issue tracker of the upstream GitHub repository (the
`origin` remote, `BenLeadbetter/flambe`). Manage them there with `gh`, the usual way.
Don't keep bug lists in the repo, in memory, or in TODO comments. A `FIXME:` in the
code can point at an issue, but the issue is the record.

- **Before filing**, search open and closed issues (`gh issue list --search …`) so
  you don't file a duplicate. Comment on an existing issue rather than opening a
  second one.
- **File only confirmed bugs.** That means the user reported it, or you reproduced
  it. Don't file a hunch. Label it `bug`.
- **Fixes** reference the issue (`Fixes #N` in the commit or PR) so that merging
  closes it.
- Filing, commenting on and closing issues are outward-facing. Do them when the user
  asks, or confirm with them first.
