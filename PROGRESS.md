# Progress ledger

Updated 2026-12-24. Evidence levels are defined in [docs/TESTING.md](docs/TESTING.md).
**Nothing has been tested on a physical device, a failing drive or a real backup.**

| Part | State | Evidence |
|---|---|---|
| Core model, verified export, planner | Built | Tests |
| Drive listing, raw reading, Android file transfer | Built | Simulated ADB server. Raw reading as administrator never run |
| Disk imaging with resume | Built | Synthetic faults |
| Search by content | Built | Synthetic, 15 independent files |
| FAT, exFAT, NTFS recovery | Built | Synthetic, two Microsoft images for existing files |
| Search for lost partitions, reading whole disks | Built | Synthetic images. Listing disks ran on one computer; reading one as administrator never did |
| iPhone and iPad backups | Built | Synthetic, cross-checked with an unrelated tool |
| WhatsApp chats, deleted messages in backups | Built | Synthetic databases only. Not reviewed independently |
| Scam and recovery guidance | Built | Links opened on 2026-12-24 |
| SQLite recovery | Built | Independent |
| Desktop application | Built | Release build run on generated data: image scan, encrypted backup, database, export, and removal of decrypted copies on closing |
| Command line | Built | Tests |
| Windows installer | Built, unsigned | Not installed on a clean computer |
| Independent review | First round done | 30 findings by two reviewers. All were fixed, except the remainders listed below. The fixes themselves were not reviewed independently |

## Known remainders

- A folder whose cluster chain is broken is reported, but its files are not
  found by name. Search by content can still find them
- Another network alias of this computer is not recognised as the source drive
- An unusually large iPhone message database uses memory in proportion to its rows
- No parser has been fuzzed beyond the mutation tests in this repository

## Not built

- Photos library and Android backup parsers
- Creating or restoring iPhone backups, and talking to iPhones directly
- Repair guidance beyond the plans on the start page
- Other languages, macOS and Linux applications, automatic updates

## Needed before a stable release

1. Real devices, drives and backups, with results in docs/COMPATIBILITY.md
2. A code-signing certificate
3. Installation on a clean Windows 10 and Windows 11
