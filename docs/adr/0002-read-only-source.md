# ADR 0002: Sources cannot be written to

Status: accepted

**Decision.** The `Source` trait exposes only length and positioned reads. No
engine receives a path or handle to the medium being recovered.

**Consequences.** Safety is a property of the types and not of reviewer
attention. Future repair features that must write will need a separate,
explicitly named interface with its own confirmation flow.
