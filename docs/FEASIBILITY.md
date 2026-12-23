# Feasibility

What each module can truthfully do, and what limits it. Implementation status is
tracked in [PROGRESS.md](../PROGRESS.md); this page is about what is possible.

**Ratings.** *Supported*: feasible in general. *Conditional*: needs stated
prerequisites. *Experimental*: results vary and cannot be predicted. *Hardware*:
cannot be claimed before physical testing. *Infeasible*. *Excluded*: possible in
some cases, but not built for security or authorisation reasons.

## A. Data recovery

| Capability | Rating | Limits |
|---|---|---|
| iOS backup browsing, unencrypted | Supported | Only what the backup contains |
| iOS backup browsing, encrypted | Conditional | Correct password required; Apple cannot reset it either |
| Deleted files on a live modern iPhone | Infeasible | Each file has its own key, and the host gets no raw flash access |
| Deleted rows in iOS app databases | Experimental | Depends on free pages surviving; vacuuming removes them |
| Android shared storage | Conditional | USB debugging and on-device authorisation, or MTP |
| Android private app data | Infeasible without root | Other apps' data directories are closed to ADB |
| Undelete on Android internal storage | Infeasible without root | Encrypted, and no block access |
| Android `.ab` archives | Conditional | Password if encrypted; many apps opt out of the backup |
| Undelete on FAT and exFAT | Conditional | Allocation chain is usually gone; fragmented files may be wrong |
| Undelete on NTFS | Conditional | MFT record must not have been reused |
| Undelete on ext4 and HFS+ | Experimental | File mapping is generally wiped; relies on journal remnants |
| Undelete on APFS | Experimental | Snapshots and old checkpoints only |
| File carving | Supported | Loses names and paths; assumes contiguous data |
| SSD after TRIM | Infeasible | The drive no longer returns the old data |
| BitLocker volumes | Conditional | Recovery key or password required |
| Imaging failing disks | Hardware | Physically damaged media needs a laboratory |
| SMART | Hardware | USB bridges and RAID drivers often block it |

## B. Repair and access

| Capability | Rating | Limits |
|---|---|---|
| Recovery and DFU detection | Hardware | Identified by USB product ID |
| iOS update that keeps data | Hardware | Never guaranteed; Apple must still sign the firmware |
| iOS erase restore | Hardware | Destroys data |
| Android fastboot restore | Hardware | Locked devices refuse it; unlocking wipes the device |
| Account and access recovery guidance | Supported | Directs to official processes |
| Lock-screen, activation-lock or FRP bypass | Excluded | Defeats owner protection |
| Password guessing for backups | Excluded | Indistinguishable from an attack |
| Windows startup repair | Conditional | Wraps documented Windows tools; writes to the system |

## C. Transfer and backup

| Capability | Rating | Limits |
|---|---|---|
| Android file transfer | Conditional | Shared storage only |
| Creating iOS backups | Hardware | Needs Apple's device service on Windows |
| WhatsApp crypt15 with the 64-digit key | Conditional | Key must be supplied by the user |
| WhatsApp password or passkey backups | Infeasible | No verified offline route |
| WhatsApp crypt12 and crypt14 | Infeasible without root | Key file is in private app storage |
| Cross-platform WhatsApp migration | Excluded | Official routes exist; we link to them |
| Android screen mirroring | Conditional | scrcpy, Apache-2.0 |
| iOS screen control | Infeasible | No supported host interface found |
| Contacts and calendar files | Supported | VCF, CSV and ICS are open formats |

## D. Utilities

| Capability | Rating | Limits |
|---|---|---|
| iOS location simulation | Hardware | Developer Mode; iOS 17 and later need a tunnel |
| Android battery information | Conditional | Capacity and cycle count vary by vendor |
| Exact duplicate detection | Supported | |
| SQLite deleted-record recovery | Experimental | None if `secure_delete` was on |
| Secure erase of a whole drive | Hardware | Depends on controller support |
| Secure deletion of single files on flash | Infeasible | Overwriting does not reach the original cells |

## Do commercial tools recover deleted phone data?

Vendors advertise it, some with success rates of 98 or 99 percent and no published
method. We found no independent test that supports those figures. The technically
plausible part is reading backups, "Recently Deleted" folders and database
remnants. File-level undelete on a modern iPhone is not plausible. OpenRescue
says so in the interface.
