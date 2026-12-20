---
"periscope-mcp": minor
---

Attention tools are now clients of phlow's attention board, the board of record: periscope forwards publish, focus, alignment, and decide to phlow and holds no board state of its own. Adds the `--phlow-bin` flag naming the phlow binary, and XDG config file support: settings resolve flag > `$XDG_CONFIG_HOME/periscope/periscope.toml` > compiled-in default.
