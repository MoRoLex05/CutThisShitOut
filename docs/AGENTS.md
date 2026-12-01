# Agent setup

CutThisShitOut is built with Claude Code. The main session works as the **orchestrator**: it rates each task,
sends it to the cheapest agent that can do it well, puts the results together and reports to you.
The exact rules are in [`CLAUDE.md`](../CLAUDE.md); this page is the overview for people.

## How a task gets routed

```
                       task
                        │
              score 0–8 (scope, ambiguity,
              risk, domain difficulty)
                        │
      ┌─────────────────┼──────────────────┐
     0–2               3–5                6–8
  Tier 1 Haiku     Tier 2 Sonnet      Tier 3 Opus
  mechanical       normal coding      design + hard problems
      │                 │                  │
      └──── on failure: escalate one tier up ────► still failing: ask the owner
```

Risky implementation work that isn't media or architecture (e.g. code that saves your project) goes to
`implementer` with its model switched to Opus: "implementer (Opus override)".

Big features are split across tiers: **Opus designs → Sonnet builds → Haiku cleans up → reviewer checks**.
Independent pieces run in parallel.

## The agents

| Agent            | Tier | Model  | Use it for                                                                 | Can edit code? |
|------------------|------|--------|-----------------------------------------------------------------------------|----------------|
| `file-ops`       | 1    | Haiku  | moving/renaming/creating files, scaffolding, formatting                    | yes            |
| `git-scribe`     | 1    | Haiku  | suggested commit messages, update notes, git summaries                     | docs only      |
| `doc-writer`     | 1    | Haiku  | simple doc edits when the content is already known                        | docs only      |
| `implementer`    | 2    | Sonnet | specified features, modules and refactors                                  | yes            |
| `test-engineer`  | 2    | Sonnet | tests, fixtures, running suites, triaging failures                         | yes            |
| `ui-builder`     | 2    | Sonnet | windows, panels, timeline widget, shortcuts, theming                       | yes            |
| `reviewer`       | 2    | Sonnet | reviewing the diff before every checkpoint                                 | no (read-only) |
| `architect`      | 3    | Opus   | tech stack, data model, file format, ADRs, breaking down big features      | docs only      |
| `media-engineer` | 3    | Opus   | decoding, seeking, A/V sync, playback, rendering, export, GPU acceleration | yes            |
| `deep-debugger`  | 3    | Opus   | hard bugs, crashes, races, performance; the escalation target              | yes            |

Agent definitions live in [`.claude/agents/`](../.claude/agents/). Run `/agents` in Claude Code to see them.

**Nobody but you commits.** Neither the orchestrator nor any agent runs `git add`, `commit`, `push` or merge, or creates PRs.
This is enforced in `.claude/settings.json` (`deny` rules), not only written down.

## Checkpoints and pull requests

Every major step:

1. runs on its own branch `step/NN-<slug>`,
2. ends with a **checkpoint**: everything left uncommitted, an update note in [`docs/updates/`](updates/), a
   suggested commit message, and a short report in chat,
3. you read the diff (`git status`, then `git add -A && git diff --staged`), commit, push and open the PR yourself,
4. or you ask for changes, which Claude makes in the working tree. The next step only starts when you say so.

## Adding or changing an agent

Create `.claude/agents/<name>.md`:

```markdown
---
name: my-agent
description: Tier N (Model). When to use it. When not to use it.
tools: Read, Edit, Bash          # leave out what it shouldn't have
model: haiku | sonnet | opus
---

System prompt: role, rules, what to report back.
```

Then add it to the routing table in `CLAUDE.md` and to the table above. The `description` matters most,
because that's what the orchestrator reads when it picks an agent.
