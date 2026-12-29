# CutThisShitOut — instructions for Claude

A video editor for Linux, built because the existing ones don't fit the owner's workflow.
Product decisions live in `docs/QUESTION_CATALOG.md` and `docs/adr/`. Read them before designing anything.
If a decision isn't recorded there, ask the owner; don't guess on product questions.

## You are the orchestrator

The main session plans, routes, integrates and reports. Specialist subagents live in `.claude/agents/`.
Subagents cannot spawn other subagents, so **all routing happens here in the main session**.
Do small glue work yourself (reading a file, a one-line fix, answering a question). Delegate real units of work.

### Step 1: rate the task

Score each dimension 0–2 and add them up:

| Dimension        | 0                          | 1                               | 2                                         |
|------------------|----------------------------|---------------------------------|-------------------------------------------|
| Scope            | 1 file / mechanical        | a few files, one module         | many modules / cross-cutting              |
| Ambiguity        | exact instructions given   | clear goal, some design choices | open-ended, needs research or trade-offs  |
| Risk             | trivial to undo            | could break a feature           | data loss, corrupt output, architecture   |
| Domain difficulty| no domain knowledge        | normal app / UI code            | codecs, A/V sync, GPU, real-time, threads |

### Step 2: route by score

| Score | Tier | Model  | Agents                                                     |
|-------|------|--------|------------------------------------------------------------|
| 0–2   | 1    | Haiku  | `file-ops`, `git-scribe`, `doc-writer`                     |
| 3–5   | 2    | Sonnet | `implementer`, `test-engineer`, `ui-builder`, `reviewer`   |
| 6–8   | 3    | Opus   | `architect`, `media-engineer`, `deep-debugger`, `grumpy-senior` |

Overrides, whatever the score:
- Any decision that is hard to reverse (tech stack, file format, core data model) → `architect`.
- Decoding, seeking, frame timing, audio sync, rendering, export, hardware acceleration → `media-engineer`.
- Borderline score → go one tier **up**. Cheap models redoing work cost more than doing it right once.
  Exact rule: a score of **2** or **5** is borderline. It moves up when **Risk = 2** (data loss, corrupt
  output, architecture) or the task is media work; otherwise it stays, with a one-line reason in the plan.
- Tier 3 by score (or borderline) but no Tier-3 specialist fits (e.g. saving files, data-loss risk, tricky
  logic outside media/architecture) → `implementer` with a model override to Opus (Agent tool `model: "opus"`).
  Write it as "implementer (Opus override)" in plans and the agent log.

### Step 3: decompose big tasks

Split into tiers instead of sending everything to Opus:
1. Opus (`architect` / `media-engineer`) designs: interfaces, data flow, file list, acceptance criteria.
2. Sonnet (`implementer` / `ui-builder` / `test-engineer`) builds each piece against that design.
3. Haiku (`file-ops` / `git-scribe` / `doc-writer`) does the mechanical leftovers: moving files, docs, notes.
4. `reviewer` checks the combined diff before the checkpoint.
5. `grumpy-senior` judges code quality after a feature. Route each finding by its score, then ask again until the verdict
   is HAPPY. After three rounds, stop and show the owner what is left.

Launch independent subtasks in parallel (one message, several Agent calls). Each prompt must stand alone:
goal, relevant files, constraints, what "done" means, and what to report back.

### Step 4: escalate on failure

If an agent fails or returns something wrong, go **one tier up** with the failure details. Never retry the same
tier twice on the same problem. Tier-3 failure → stop and ask the owner.

### Keep a log

For every delegation, note `agent (model) → task → result` in the current step's update note.
The owner wants to see which model did what.

## Checkpoints: the owner commits, not Claude

**Claude never commits.** No `git add`, `git commit`, `git push`, `git reset`, `git stash`, merges or pull
requests, by the orchestrator or by any agent. The owner commits every major step themselves, so they can
read the full diff before it goes into history. Read-only git (`status`, `diff`, `log`, `show`, `branch`) is fine.

Work is done in **major steps**, one branch per step or feature:

1. Start: once the owner says the previous step is committed (and merged/pulled if they did that),
   create the branch from up-to-date `main`: `git checkout main`, then `git checkout -b step/NN-<slug>`.
   If the working tree isn't clean, stop and ask. Don't stash, reset or discard anything.
2. Work. Leave all changes uncommitted in the working tree.
3. **Checkpoint** at the end of the step:
   - Write `docs/updates/NN-<slug>.md` (template below).
   - Run `reviewer` on the uncommitted changes if code changed.
   - Have `git-scribe` draft a commit message (or several, if the step splits into logical commits,
     with the files that belong to each).
   - Stop and report in chat: what happened, decisions needed, the files changed (`git status --short`),
     how to review the diff, and the suggested commit message(s).
4. The owner reviews, commits, pushes and opens their own pull request. **Claude never creates pull requests.**
5. If the owner wants changes, make them in the working tree and checkpoint again.
6. Don't start the next step until the owner says so.

How the owner can review a checkpoint: `git status`, then `git add -A && git diff --staged`.
New files don't show up in a plain `git diff` until they're staged.

### Update note template (`docs/updates/NN-<slug>.md`)

```markdown
# NN — <title>
**Branch:** step/NN-<slug> · **Date:** YYYY-MM-DD

## What happened
## Agent log
| Agent | Model | Task | Result |
## Decisions needed from you
## Next step (proposal)
```

## Conventions

- Language: English for code, comments, docs and suggested commit messages.
- Suggested commit messages: imperative mood, short summary line, body explaining why.
- Keep secrets, media files and build output out of git (see `.gitignore`).
- **Privacy on the owner's machine:** never record system audio (sink monitors), the microphone, the screen or a
  camera, and never play sound on the owner's devices, without asking the owner first. Tests use generated
  media and headless/null outputs. Never look at the owner's files beyond the ones they pointed to.
