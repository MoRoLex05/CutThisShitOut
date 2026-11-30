# 01 — Multi-agent setup
**Branch:** step/01-agent-setup · **Date:** 2026-12-01

## What happened
- **Repo location fixed.** `git init` had been run in the home folder (`/home/moritz`), so the repo could see
  `~/.ssh`, `~/.git-credentials` and everything else in home. `.git` and `README.md` were moved into
  `~/projects/CutThisShitOut/`. History and remote are unchanged (`640c8ef`, origin = GitHub).
- **Routing rules** in `CLAUDE.md`: each task gets a score from 0 to 8 (scope, ambiguity, risk, domain difficulty).
  0–2 goes to Haiku, 3–5 to Sonnet, 6–8 to Opus. Media-pipeline and hard-to-reverse decisions always go to Opus.
  When unsure, go one tier up. On failure, escalate one tier.
- **10 subagents** in `.claude/agents/`: 3 on Haiku, 4 on Sonnet, 3 on Opus. Overview in `docs/AGENTS.md`.
- **Checkpoint workflow**: one branch per step. At the end of a step Claude stops with everything **uncommitted**,
  plus an update note and a suggested commit message. You review the diff, commit, push and open the PR.
  Claude never commits, pushes or creates PRs. `deny` rules in `.claude/settings.json` enforce this.
- `.gitignore` keeps media files, secrets and build output out of git. `.github/pull_request_template.md` is there
  for your own PRs.
- **Corrections during this step:** Claude had first committed itself and planned to open PRs. You asked for
  neither, so those two commits were undone with `git reset --mixed` (all files kept) and the rules were rewritten.

## Agent log
| Agent | Model | Task | Result |
|-------|-------|------|--------|
| (orchestrator) | Opus | wrote the setup files, rewrote the commit/PR rules | done |
| doc-writer | Haiku | update docs: owner opens PRs (first live test of the agents) | done, diff checked by orchestrator |
| git-scribe | Haiku | draft the suggested commit message for this checkpoint | see chat |

## Decisions needed from you
None. Review and commit.

## Next step (proposal)
Step 02: the interactive question catalog (vision, platform, tech stack, editing model, effects/audio,
automation, performance/files, export/licence). Answers go to `docs/QUESTION_CATALOG.md`.
