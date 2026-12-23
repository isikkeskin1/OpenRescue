# Testing

## Evidence levels

Every claim in COMPATIBILITY.md uses one of these labels.

| Label | Meaning |
|---|---|
| Synthetic | Passes against fixtures our own code generated |
| Independent | Passes against data produced by third-party software |
| Emulator | Passes against an emulated device |
| Physical | Passes against real hardware, with model and OS version recorded |

Synthetic results never justify a claim about real hardware. A fixture and a
parser written by the same author can share the same misunderstanding.

## Approach

Fixtures are generated in code from fixed seeds, with known ground truth, so
tests can measure precision and recall and not only the absence of a crash.
No personal data is used.

- Unit tests sit beside the code.
- Ground-truth tests compare recovered bytes with the originals.
- Corruption tests mutate valid fixtures and require no panic and bounded work.
- Export tests cover traversal, collisions and same-volume refusal.

## Commands

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cd apps/desktop && npx tsc --noEmit && npx vitest run
```

`crates/app-service/tests/end_to_end.rs` makes the same calls as the interface,
from opening a source to comparing the saved files.
