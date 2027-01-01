# Touch map — ai-mcp-mcp-skill-async-develop-periscope

What this skill touches across the estate, extracted from the
bundle's own text. Paths use $-variable form wherever a variable
form exists (path-variable convention, 2026-12-20) and are
machine-named (hatch / primo) where a concrete path remains.

mcp_servers:
  - periscope
mcp_tools:
  - run_format
  - run_lint
binaries:
  - nvim
paths_read:
  - $HOME/.GH/Qompass/periscope (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/night-20261219/sections/GQ16-17.md (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/sprite-surface-mcp-home-20261219/DETERMINATION.md (machine: hatch or primo (mirror trees exist on both))
paths_written:
  - $HOME/workspace/sprite-surface-periscope-fold-20261219/RECORD.md (machine: hatch or primo (mirror trees exist on both))
  - /opt/periscope/bin/ (machine: primo)
processes_services:
  - none named in the bundle text
sibling_skills:
  - ai-mcp-mcp-skill-async-verify-publish (SK-0017)
  - dev-rust-cargo-publish-crates (SK-0174)
external_services:
  - none named in the bundle text

provenance:
  generated_from: bundle text (text-extracted)
  sources: SKILL.md, references/charter-boundaries-20261220.md, skill-card.md
  date: 2026-12-20
  verification: pending batch spot-verification

provisioning:
  generated: 2026-12-20, skill-flakes tranche, from this map's binaries field
  flake: flake.nix + flake.lock in the bundle root
  rows:
    - binary: nvim
      provisioned_by: flake
      flake_attrs: neovim
