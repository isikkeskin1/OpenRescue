# Threat model

## Assets

1. The user's original data. Losing it is the worst outcome.
2. The privacy of what is extracted: messages, photos, contacts.
3. Backup passwords and derived keys.
4. The integrity of the user's computer.

## Untrusted inputs

Every disk, image, backup, database and device response is attacker-controlled.
A memory card received from someone else is a realistic delivery route.

| Threat | Mitigation |
|---|---|
| Writing to the source destroys recoverable data | `Source` has no write method; files are opened read-only; export refuses the source volume |
| Malformed structures crash or hang a parser | Checked arithmetic, bounded loops, cycle detection, allocation limits; corruption property tests |
| Path traversal through recovered names (`..\..\Startup\x.exe`) | One sanitiser in the export path; names are reduced to safe components |
| Script injection through file names in the UI | Text nodes only, never HTML; strict content security policy |
| Backup password leakage | Held in memory for the operation, zeroised, never logged or persisted |
| Extracted data left behind | Temporary databases are created in private temp directories and removed on close |
| Web content reaching the system | No remote content, no shell or filesystem plugin, narrow command set |
| Tampered release | Checksums published per release; code signing is an open requirement |
| Vulnerable dependency | Lockfile, `cargo audit` and `cargo deny` in CI |

## Misuse

OpenRescue can read data from a device or backup, so it could be used on someone
else's. We do not implement lock bypass, password guessing, or anti-theft
circumvention. Encrypted backups need the correct password. Android access needs
the on-device authorisation prompt.

## Known gaps

- Parsers run in the application process. Moving them to a restricted child
  process is planned for Phase 6.
- Builds are not code-signed, so Windows SmartScreen will warn.
- Zeroising cannot cover copies made by the operating system, such as page files.
