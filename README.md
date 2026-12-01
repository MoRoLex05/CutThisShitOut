# CutThisShitOut

A video editor for Linux, built because the existing ones don't fit how I edit.

**Status:** pre-alpha. Planning phase, no code yet.

## How this project is built

Development is done with Claude Code using a tiered multi-agent setup: simple work goes to Haiku,
normal coding to Sonnet, architecture and media-pipeline work to Opus.
Every major step lands as a pull request that gets reviewed before it's merged.

- [`CLAUDE.md`](CLAUDE.md): routing rules and the checkpoint/PR workflow
- [`docs/AGENTS.md`](docs/AGENTS.md): overview of all agents
- [`docs/updates/`](docs/updates/): one note per major step
- [`docs/QUESTION_CATALOG.md`](docs/QUESTION_CATALOG.md): product decisions and backlog

## License

GPL-3.0-or-later. See [`LICENSE`](LICENSE).
