# Research

Phase 0 research, carried out 2026-12-23. Detailed findings with source links:

- [Storage, filesystems and databases](research/storage.md)
- [Mobile devices, backups and repair](research/mobile.md)

Conclusions drawn from it are in [FEASIBILITY.md](FEASIBILITY.md),
[COMPETITORS.md](COMPETITORS.md) and [LICENSE_AUDIT.md](LICENSE_AUDIT.md).

## How far to trust it

Most pages were read through a summarising fetcher or as search results, not in
full. Items marked `[search]` or "could not verify" need a direct check of the
primary source before they are repeated in user-facing text. Nothing in the
research was tested on a device.

## Findings that changed the design

1. **No official NTFS on-disk specification was found.** The NTFS parser must be
   checked against volumes created by Windows, not only our own fixtures.
2. **exFAT leaves the fields of a deleted entry formally undefined.** They are
   treated as hints, validated, and never reported above medium confidence.
3. **Free recovery without a cap already exists** (PhotoRec, Windows File
   Recovery). OpenRescue has to differ in usability, provenance and honesty.
4. **Existing Rust filesystem crates read live files.** None that we reviewed
   advertises deleted-file recovery, which supports ADR 0003.
5. **Google's platform-tools binaries have restrictive terms.** We do not bundle
   them. OpenRescue uses an ADB server the user already has.
