# Duet

A native desktop port of [copane](../copane) (a terminal editor with an AI coding CLI beside it)
in Rust with egui. See [PLAN.md](PLAN.md) for the phases and what is ported so far.

```sh
cargo run -p duet-app --release -- [folder | file]
cargo test
```

Config: `~/.config/duet/config.json`, same keys as copane (copane's file is used until Duet has its own).
