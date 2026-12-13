# CLAUDE.md — periscope

Read `AGENTS.md` first: it is the primary instruction file for this repo.
Do not assume another instruction file was auto-loaded. If anything here
conflicts with `AGENTS.md`, surface the conflict instead of silently
weakening the repo's rules.

## Claude Code notes

- Skills discovery: `.claude/skills/` is the Claude Code skills slot for
  this repo, where skills are present.
- Project memory, where present, lives under `.agents/memory/`.
- Keep the broker boundaries in `AGENTS.md`: never signal or close an
  editor the broker did not spawn, refuse project-local config
  execution, and never write files to disk from format/lint tools.
- Verification: the Cargo test suite on the host (which also runs the
  one protocol test skipped in the sandbox), or `nix flake check`.
