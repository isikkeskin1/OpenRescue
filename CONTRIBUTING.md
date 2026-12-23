# Contributing

The most useful contribution is a compatibility report from real hardware or a
real backup, including when it did not work.

## Rules for code

- Sources are read-only. Nothing may write to the drive, image or backup being recovered.
- Never show a result, percentage or success that was not measured.
- Input is hostile. A damaged file must give an error or a partial result, never a panic or endless work.
- Do not log names, contents or passwords.
- No lock bypass, credential guessing or anti-theft removal.
- No personal data in fixtures. Generate them in code.

## Before a pull request

```
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd apps/desktop && npx tsc --noEmit && npx vitest run
```

Say how you checked the change, using the evidence levels in
[docs/TESTING.md](docs/TESTING.md). New dependencies must pass `cargo deny check`;
run `python scripts/notices.py` after adding one.

By contributing you agree to license your work under GPL-3.0-or-later.
