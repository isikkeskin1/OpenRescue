# ADR 0003: Original parsers for core formats

Status: accepted

Most existing libraries answer "what files exist?". Recovery needs "what remains
of files that no longer exist?", including the parts a normal reader rejects.

**Decision.** Write our own bounded, fault-tolerant parsers for partition tables,
FAT, exFAT, NTFS metadata and SQLite pages. Use established crates for
cryptography, hashing, property lists and live SQLite access.

**Consequences.** More code to test, and a duty to check it against data produced
by independent software. It also avoids linking copyleft code into the core.
