# Compatibility

Evidence levels are defined in [TESTING.md](TESTING.md). **Nothing here has been
tested on physical hardware yet.** Reports are welcome.

## Drives and images

| Feature | Evidence | Limits |
|---|---|---|
| MBR and GPT partitions, search for lost ones | Synthetic | The app does not offer the search for lost partitions yet |
| Deleted files on FAT12, FAT16, FAT32, exFAT | Synthetic; one Microsoft FAT12 image, existing files only | A fragmented deleted file cannot be followed. FAT32 volumes with more than 65,535 clusters give low confidence |
| Deleted files on NTFS | Synthetic; one Microsoft NTFS image, existing files only | Compressed and encrypted (EFS) files are listed but cannot be saved |
| Search by content | Synthetic; 15 files made by other software | Assumes a file is stored in one piece. Names are lost. Only PNG and uncompressed ZIP content is verified; other formats are checked by structure |
| Imaging, bad areas, resume | Synthetic faults | Never run on a failing drive. Images started with an earlier build cannot be continued |
| Reading a connected drive directly | Not tested | Needs administrator rights |
| BitLocker, ext4, HFS+, APFS | Detected only | Search by content still works if the volume is not encrypted |

## iPhone and iPad backups

| Feature | Evidence | Limits |
|---|---|---|
| Opening plain and encrypted backups | Synthetic; an unrelated decryption tool agreed on the same generated backup | iOS 9 and earlier are not supported |
| Messages, contacts, calls, notes | Synthetic | Table layouts come from public research and may differ between iOS versions. Locked notes cannot be read |
| Backup without its index | Synthetic | Only for unencrypted backups. Names are lost |

## Android

| Feature | Evidence | Limits |
|---|---|---|
| Copying files over USB | Simulated server | Needs Google Platform Tools and an unlocked phone with USB debugging. Shared storage only |

## SQLite

| Feature | Evidence | Limits |
|---|---|---|
| Reading damaged files, deleted rows, `-wal` and `-journal` files | Independent: databases made by SQLite itself | No database from a real app was tested. Rows SQLite has overwritten are gone. Similar tables can leave a row's table unknown |

## Systems

Windows 11 x64 was used for development. Windows 10 should work and was not
tried. The engines are written to build on Linux, which CI is set up to check
but has not yet run. There is no macOS or Linux application.
