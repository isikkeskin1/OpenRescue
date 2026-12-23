# Storage, filesystem and database research

Research date: 2026-12-23

**Labels:** unmarked claims were read through a fetch summary of the linked page. **[search]** means a search summary only, so verify before publishing. **[inference]** means the researcher's own judgement.

## 1. Undelete mechanics per filesystem

- **FAT32** (https://elm-chan.org/docs/fat_e.html, secondary): deletion sets `DIR_Name[0]=0xE5`. A file's cluster chain has to be freed in the FAT (entries become 0). The start cluster is split across `FstClusHI/LO`; long-name entries carry a checksum of the short name. **[inference]** Name, size and start cluster usually allow contiguous recovery only. Whether Windows zeroes the high word is unverified. The Microsoft FAT spec text could not be extracted.
- **exFAT** (https://learn.microsoft.com/en-us/windows/win32/fileio/exfat-specification):
  - Clearing bit 7 of EntryType marks an entry unused (85h→05h, C0h→40h, C1h→41h).
  - The other fields are then formally *undefined* and may be overwritten, so treat leftover FirstCluster/DataLength as hints and validate them.
  - `NoFatChain=1` means a contiguous file whose FAT entries are invalid.
  - Allocation lives in a bitmap, not the FAT.
- **NTFS** **[search]**: the FILE record in-use flag is cleared and the $MFT bitmap bit is freed; data is not zeroed. Records and clusters can be reused. https://web.cecs.pdx.edu/~dmcgrath/courses/Su26/forensics/ntfs_analysis.html , https://man.archlinux.org/man/extra/ntfsprogs/ntfsundelete.8.en . No official on-disk NTFS specification was found.
- **ext4:**
  - The journal is metadata-only by default (https://docs.kernel.org/filesystems/ext4/journal.html).
  - **[search]** Deletion wipes the inode's mapping. Recovery relies on older inode copies in jbd2, leftover directory entries, orphaned extent nodes (magic 0xF30A) and carving. Sources disagree on how much of multi-level trees survives. https://github.com/lwd20/Ext4Recover , https://www.academia.edu/107440812/An_analysis_of_Ext4_for_digital_forensics
  - Could not verify in kernel source (rate limited).
- **HFS+** (https://developer.apple.com/library/archive/technotes/tn/tn1150.html): catalog B-tree, allocation bitmap, optional journal; CNIDs are not normally reused. The fetched part does not state what survives deletion. **[search]** Catalog records can be overwritten quickly: https://web.cecs.pdx.edu/~dmcgrath/courses/Su26/forensics/apple.html
- **APFS** **[search]**: copy-on-write and snapshots can leave old versions, but not reliably. https://www.os3.nl/_media/2019-2020/courses/rp1/p08_report.pdf . Apple's reference (https://developer.apple.com/support/downloads/Apple-File-System-Reference.pdf) downloaded but its text could not be extracted, so no primary-source claim.

**Proposed matrix [inference]:** NTFS and FAT/exFAT supported with conditions; ext4 and HFS+ experimental; APFS snapshot reading or carving only, experimental; encrypted volumes only with the key.

## 2. TRIM, flash, BitLocker, overwrite

- `Optimize-Volume -ReTrim` sends TRIM/Unmap hints for currently unused sectors and is the default optimization for SSDs **[search]**: https://learn.microsoft.com/en-us/powershell/module/storage/optimize-volume?view=windowsserver2025-ps . Weekly scheduling: third-party claim only.
- DRAT returns a consistent value after TRIM (not necessarily zeros); RZAT returns zeros **[search, vendor]**: https://rossmanngroup.com/technical-reference/what-trim-does-and-why-it-destroys-data . Bit positions unchecked against ACS.
- **[search]** Windows maps UNMAP to SCSI UNMAP or ATA TRIM: https://learn.microsoft.com/en-us/windows-hardware/drivers/storage/thin-provisioning . USB pass-through depends on UASP and the bridge (community answer only): https://learn.microsoft.com/en-us/answers/questions/811176/trim-on-external-usb-ssd . Never assume USB means recoverable.
- SD **[search, kernel list]**: after Discard the host may assume nothing about the content, while Erase yields 0s or 1s: https://lore.kernel.org/lkml/1551193825-31074-2-git-send-email-avri.altman@wdc.com/ . USB flash behaviour: could not verify.
- BitLocker: without the recovery information data is unrecoverable by design; there is also a "used space only" mode (https://learn.microsoft.com/en-us/windows/security/operating-system-security/data-protection/bitlocker/faq). `repair-bde` needs a password or recovery key, plus a key package if metadata is corrupt. It **wipes the output volume**: https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/repair-bde
- **[inference]** Overwritten or deterministically trimmed data is gone as far as software can tell. Warn users, and stop writes to the source.

## 3. Raw access, partitions, imaging, SMART

- `\\.\PhysicalDriveN` needs admin rights and `OPEN_EXISTING`; volume handles need `FILE_SHARE_WRITE`. Non-buffered volume I/O enforces alignment. The last sectors of a volume need `FSCTL_ALLOW_EXTENDED_DASD_IO`. https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew . **[inference]** Always read sector-aligned and request `GENERIC_READ` only.
- **[search]** `IOCTL_DISK_GET_LENGTH_INFO` returns length in bytes: https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-ioctl_disk_get_length_info
- **[search]** GPT: protective MBR (type 0xEE), primary and backup headers, header CRC32 and entry-array CRC32: https://uefi.org/specs/UEFI/2.10/05_GUID_Partition_Table_Format.html
- ddrescue phases (current manual): copying, trimming, **sweeping**, scraping, retrying. Mapfile block states: `?` non-tried, `*` non-trimmed, `/` non-scraped, `-` bad, `+` finished. https://www.gnu.org/software/ddrescue/manual/ddrescue_manual.html . Column layout not captured. Without a mapfile it cannot resume.
- **[search]** SMART: NVMe health log through `IOCTL_STORAGE_QUERY_PROPERTY` (https://learn.microsoft.com/en-us/windows/win32/fileio/working-with-nvme-devices); ATA through `SMART_RCV_DRIVE_DATA` (https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntdddisk/ns-ntdddisk-_sendcmdinparams). RAID/RST drivers may block it (Q&A): https://learn.microsoft.com/en-us/answers/questions/2202844/retrieve-health-information-e-g-smart-remaining-li

## 4. Carving and test data

- **[search]** PhotoRec infers block size, matches headers block by block, uses header-declared sizes where available, assumes mostly contiguous files and loses names and paths: https://www.cgsecurity.org/wiki/photoRec
- **[search, secondary]** Garfinkel, DFRWS 2007: about 6% of files fragmented; JPEG about 16%, Word 17%, AVI 22%. Two fragments is the most common case (bifragment gap carving). Old drive sample. https://dfrws.org/presentation/carving-contiguous-and-fragmented-files-with-object-validation/ , https://en.wikipedia.org/wiki/File_carving
- **Digital Corpora** **[search]**: original content is CC0, but third-party material inside images is excluded: https://digitalcorpora.org/?p=766
- **CFReDS** **[search]**: mixed NIST and third-party images; check terms per dataset: https://www.nist.gov/itl/csd/secure-systems-and-applications/computer-forensics-tool-testing-program-cftt/cfreds
- **DFTT:** 14 images, including FAT and NTFS undelete and two carving tests. No license stated, so download in tests or ask before redistributing: https://dftt.sourceforge.net/

## 5. SQLite

- **[search]** Format: freelist trunk and leaf pages; in-page freeblocks (minimum 4 bytes) and fragments of 1–3 bytes: https://www.sqlite.org/fileformat.html
- **[search]** WAL: a frame is valid only if its salts match the header and the cumulative checksum passes. On WAL reset salt-1 increments and salt-2 is randomized: https://www.sqlite.org/walformat.html . **[inference]** Stale frames remain useful for forensic recovery but must be labelled as such. Work on copies of db, -wal and -shm, since opening can checkpoint.
- `secure_delete` zeroes deleted content, normally off by default; FAST can leave freelist traces; FTS shadow tables are an exception. `auto_vacuum` defaults to NONE; FULL truncates free pages at commit: https://sqlite.org/pragma.html
- `.recover` and the recovery API scan the freelist by default (`--ignore-freelist` to skip). Orphans go to `lost_and_found`; output can be wrong or resurrect deleted rows: https://www.sqlite.org/recovery.html
- Tools: undark BSD-3-Clause (https://github.com/DavidVentura/undark); FQLite repo says Apache-2.0 (https://github.com/pawlaszczyk/fqlite), an older announcement says MPL-2.0/GPL-3.0+ **[search]**; bring2lite **CC-BY-NC** (https://github.com/bring2lite/bring2lite), so do not use its code.

## 6. Competitors (vendor claims)

| Product | Free limit | Platforms and capabilities |
|---|---|---|
| Recuva | No recovery cap reported; Pro adds virtual drive support, updates, support | Windows; https://www.ccleaner.com/recuva **[search]** (fetch returned 403) |
| Disk Drill | Windows: 100 MB recovery; unlimited scan and preview | Windows, macOS; https://www.cleverfiles.com/free-data-recovery.html **[search]** |
| EaseUS DRW | 500 MB, up to 2 GB after social sharing | Claims NTFS, FAT, exFAT, ext, HFS+, APFS, ReFS (lists differ by page); https://www.easeus.com/data-recovery-review/easeus-data-recovery-wizard-free-version.html **[search]** |
| R-Studio | Demo: files under 1024 KB (lower over network) | Win/Mac/Linux; NTFS, ReFS, FAT, exFAT, HFS+, APFS, ext, XFS; https://www.r-studio.com/Data_Recovery_Download.shtml **[search]** |
| TestDisk/PhotoRec | Free, GPL | Win/Linux/BSD/macOS; TestDisk undeletes FAT, exFAT, NTFS, ext2; https://www.cgsecurity.org/wiki/TestDisk |
| winfr | Free | Windows 10/11, command line, separate destination drive; Regular (NTFS) and Extensive (all supported filesystems); https://support.microsoft.com/en-us/windows/experience/backup-recovery/windows-file-recovery |

**[inference]** "Free, no cap" alone is not a differentiator: PhotoRec and winfr already offer it.

## 7. Secure erase

- SP 800-88 **Rev.2** is final (September 2025) and supersedes Rev.1: https://csrc.nist.gov/pubs/SP/800/88/r2/final . The body and FAQ could not be read, so cite no technique-level requirement from Rev.2 yet.
- **[search]** ATA Secure Erase via hdparm needs a security password set; BIOS freeze and USB/RAID bridges cause failures (wiki marked obsolete): https://ata.wiki.kernel.org/index.php/ATA_Secure_Erase
- **[search]** NVMe Sanitize offers Block Erase, Crypto Erase and Overwrite; support is per controller; Sanitize persists across reset and covers more than Format: https://nvmexpress.org/faq-items/how-do-you-securely-erase-data-on-an-nvme-ssd/
- **[search]** Flash overwrite is unreliable: Wei et al. (FAST 2011) found per-file sanitizing failed, double full overwrite usually but not always worked, and some built-in commands were buggy: https://static.usenix.org/event/fast11/tech/full_papers/Wei.pdf
- **[inference]** Do not offer "secure shred a file" on SSDs or USB flash as a guarantee.

## 8. Licenses and use

| Component | SPDX (source) |
|---|---|
| TestDisk/PhotoRec | GPL-2.0-or-later (https://github.com/cgsecurity/testdisk/blob/master/src/photorec.c) |
| Sleuth Kit | Mixed: CPL-1.0, IPL-1.0, Apache-2.0, MIT, BSD-3-Clause, GPL-2.0 and others (https://github.com/sleuthkit/sleuthkit/blob/develop/licenses/README.md). Core per-file headers unverified |
| libfsntfs, libfsapfs, libbde | LGPL-3.0-or-later (https://github.com/libyal/libfsntfs , https://github.com/libyal/libfsapfs , https://github.com/libyal/libbde) |
| FFmpeg | LGPL-2.1-or-later by default; GPL-2.0-or-later with `--enable-gpl`; `--enable-nonfree` is unredistributable (https://github.com/FFmpeg/FFmpeg/blob/master/LICENSE.md) |
| libarchive | Mostly BSD-style, with BSD-3-Clause, public domain and CC0/OpenSSL/Apache-2.0 files (https://github.com/libarchive/libarchive/blob/master/COPYING) |
| GNU ddrescue | GPL-2.0-or-later (https://manpages.debian.org/trixie/gddrescue/ddrescue.1.en.html) |
| Tauri | MIT OR Apache-2.0; logo CC-BY-NC-ND (https://github.com/tauri-apps/tauri) |
| ntfs 0.4.0 | MIT OR Apache-2.0 (https://docs.rs/crate/ntfs/latest) |
| exfat 0.1.0 | MIT; read-only, incomplete (https://docs.rs/crate/exfat/latest) |
| fatfs 0.3.6 | MIT (https://docs.rs/crate/fatfs/latest) |
| ext4-view 1.0.0 | MIT OR Apache-2.0; read-only (https://docs.rs/crate/ext4-view/latest) |
| gpt 4.1.0 | MIT (https://docs.rs/crate/gpt/latest) |
| windows 0.101.0 | MIT OR Apache-2.0 (https://docs.rs/crate/windows/latest) |

**Use under each project license [inference, not legal advice; FSF compatibility list not fetched]:**

| Component | (a) MIT/Apache-2.0 | (b) GPL-3.0-or-later |
|---|---|---|
| Permissive crates, Tauri, libarchive | Link | Link |
| TestDisk/PhotoRec, ddrescue | Separate process only, shipping GPL text and source; or consult | Linkable ("or later") |
| libyal | Prefer dynamic linking or a separate process, meeting LGPL-3.0 relinking and notice duties | Link |
| FFmpeg, LGPL build | Dynamic link or separate process | Link; no nonfree parts |
| Sleuth Kit | Linkable with per-file obligations | CPL/IPL are generally considered GPL-incompatible: use a separate process or consult only |
| bring2lite | Consult ideas only | Same |

**Design cautions [inference]:** the Rust filesystem crates are built to read live files; none of the pages read advertises deleted-file recovery, so plan original undelete parsers. Check transitive dependencies with `cargo-deny` before picking a license.
