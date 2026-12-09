# copane-rs

A native desktop port of [copane](../copane) (a terminal editor with an AI coding CLI beside it)
in Rust with egui. See [PLAN.md](PLAN.md) for the phases and what is ported so far.

```sh
cargo run -p copane-app --release -- [folder | file]
cargo test
```

Config is shared with copane: `~/.config/copane/config.json`.
