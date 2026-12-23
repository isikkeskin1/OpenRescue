# Architecture

Decisions are recorded in [adr/](adr/). This page describes the shape they produce.

## Layers

```
apps/desktop (TypeScript UI in WebView2)      apps/cli
        | Tauri commands (narrow, typed)          |
        +--------------------+--------------------+
                             |
   filesystem-engine  carving-engine  backup-engine  database-engine
   acquisition-engine device-manager
                             |
                        rescue-core
        (Source, Artifact, Provenance, Job, Export, Planner)
```

`rescue-core` depends on no engine. Engines depend on `rescue-core` and not on
each other. Applications compose engines. A crate is created when it has working
code; empty crates for future modules are not kept in the tree.

## Core contracts

**`Source`** is random-access and read-only: `len()` and `read_at(offset, buf)`.
There is no write method, so an engine cannot write to the medium it is
recovering from. Every scanner takes `&dyn Source`, which means a physical disk,
an image file, and an in-memory fixture follow the same code path.

**`Artifact`** is one thing the user can recover. It always carries `Provenance`:
source, acquisition method, recovery method, original path if known, state
(existing, deleted, cached, backup copy, carved), integrity and confidence.
Engines must choose these explicitly; there is no default.

**`Job`** supplies cancellation and progress. Progress is reported as work done
over work known. When the total is unknown, it is reported as unknown. It is
never interpolated with a timer.

**`Export`** is the only path that writes recovered data. It sanitises names,
never overwrites, writes to a temporary name, reads the file back to verify its
SHA-256, and refuses a destination on the volume being recovered.

**`Planner`** is a deterministic rule table: situation in, ordered steps and
reasons out. The same input always gives the same plan.

## Confidence

| Level | Meaning |
|---|---|
| Verified | Bytes match an independent checksum or authenticated structure |
| High | Metadata complete and content structurally valid |
| Medium | Content plausible, but one assumption was needed (for example contiguity) |
| Low | Partial, or conflicts with other evidence |

## Process and privilege model

The desktop app runs unprivileged. Raw disks need administrator rights on
Windows; without them the app reports that and works on images. The web view has
no filesystem or shell permission and reaches the system only through the
commands we define.

## Portability

Platform calls live behind small functions with `cfg` implementations. Engines
are pure Rust over `Source` and do not call the operating system.
