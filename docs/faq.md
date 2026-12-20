# FAQ

**Q: Does Forge support Rust contracts?**
A: Yes — Forge targets Soroban contracts written in Rust.

**Q: Can I use custom templates?**
A: Yes — place them in `~/.forge/templates/`.

**Q: Which Rust target should I build for: `wasm32v1-none` or `wasm32-unknown-unknown`?**
A: Use `wasm32v1-none`. It is the target Forge templates, `doctor` and `verify` all expect, and it produces `target/wasm32v1-none/release/<crate>.wasm`. `wasm32-unknown-unknown` is the older name for the same kind of build; only use it for a project that still builds for that target, or on a toolchain that predates the `wasm32v1-none` target.

To switch, install the target and confirm it:

```sh
rustup target add wasm32v1-none
soroban-forge doctor
```

`doctor` checks for `wasm32v1-none` and reports a missing target with the install command. It also reports `wasm32-unknown-unknown` as an optional, informational check. If you build with a non-default triple, pass `--target <triple>` to the commands that resolve the wasm path (see [CLI reference](cli-reference.md)). For the full fix, see [Troubleshooting](troubleshooting.md).
