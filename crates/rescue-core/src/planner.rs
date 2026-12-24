//! Deterministic guidance: the same situation always gives the same plan.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Situation {
    Deleted,
    BrokenPhone,
    LockedOut,
    WontStart,
    LostPhone,
    Transfer,
    Backup,
    Computer,
    Unreadable,
    Hacked,
    BeforePaying,
}

impl Situation {
    pub const ALL: [Self; 11] = [
        Self::Deleted,
        Self::BrokenPhone,
        Self::LockedOut,
        Self::WontStart,
        Self::LostPhone,
        Self::Transfer,
        Self::Backup,
        Self::Computer,
        Self::Unreadable,
        Self::Hacked,
        Self::BeforePaying,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Step {
    pub title: &'static str,
    pub detail: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Link {
    pub label: &'static str,
    pub url: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Plan {
    pub situation: Situation,
    pub summary: &'static str,
    pub first: &'static [&'static str],
    /// Signs of a dishonest offer. Empty for most situations.
    pub signs: &'static [&'static str],
    pub steps: &'static [Step],
    pub limits: &'static [&'static str],
    /// The part of the application that helps, if any does.
    pub page: Option<&'static str>,
    pub links: &'static [Link],
}

// Macros, not functions: literals are promoted to `'static`, calls are not.
macro_rules! step {
    ($title:expr, $detail:expr $(,)?) => {
        Step {
            title: $title,
            detail: $detail,
        }
    };
}
macro_rules! link {
    ($label:expr, $url:expr $(,)?) => {
        Link {
            label: $label,
            url: $url,
        }
    };
}

const APPLE_ACCOUNT: Link = link!("Apple account recovery", "https://iforgot.apple.com/");
const APPLE_FIND: Link = link!("Find My", "https://www.icloud.com/find");
const APPLE_RESTORE: Link = link!(
    "Apple: if the Restore screen appears",
    "https://support.apple.com/en-us/108969",
);
const GOOGLE_ACCOUNT: Link = link!(
    "Google account recovery",
    "https://accounts.google.com/signin/recovery",
);
const GOOGLE_FIND: Link = link!("Google Find Hub", "https://www.google.com/android/find");

const APPLE_PHOTOS: Link = link!(
    "Apple: recover deleted photos",
    "https://support.apple.com/en-us/124460",
);
const APPLE_LOCK: Link = link!(
    "Apple: remove Activation Lock",
    "https://support.apple.com/en-us/108934",
);
const APPLE_PASSCODE: Link = link!(
    "Apple: forgotten passcode",
    "https://support.apple.com/en-us/118430",
);
const GOOGLE_PHOTOS: Link = link!(
    "Google Photos: trash",
    "https://support.google.com/photos/answer/6128858",
);
const WHATSAPP_RESTORE: Link = link!(
    "WhatsApp: restore chats",
    "https://faq.whatsapp.com/618575946635920",
);

/// Each is a warning, not proof. Kept free of names of companies.
const SIGNS: &[&str] = &[
    "It guarantees success, or names a success rate, before anyone has looked at your device.",
    "It says it can remove an iPhone's Activation Lock, or unlock any phone and keep the data.",
    "It lists hundreds of \"found\" files but will not open one for you until you pay.",
    "It says it recovers deleted photos from inside a modern phone without any backup.",
    "It contacted you first, by phone, message, comment or a pop-up warning.",
    "It wants gift cards, cryptocurrency, or a transfer to a private person.",
    "It asks for your passcode, account password or a code sent to you, or for remote control of your computer.",
    "It has no address, no company name and no written price.",
];

pub fn plan(situation: Situation) -> Plan {
    use Situation::*;
    let (summary, first, steps, limits, page, links): (
        _,
        &'static [&'static str],
        &'static [Step],
        &'static [&'static str],
        _,
        &'static [Link],
    ) = match situation {
        Deleted => (
            "Files deleted from a memory card, USB drive or hard disk can often be recovered while their space has not been reused.",
            &[
                "Stop using the device or drive. New data can overwrite the old.",
                "Do not install anything on the drive that lost the files.",
            ],
            &[
                step!(
                    "Check the easy places",
                    "Look in the Recycle Bin, in Recently Deleted on the phone, and in the trash of your cloud library. Apple and Google keep deleted photos there for about 30 days.",
                ),
                step!(
                    "Look for an older backup",
                    "A phone backup made before the deletion still contains the files. For messages, open it here and look under Messages, WhatsApp and Deleted messages.",
                ),
                step!(
                    "Scan the card or drive",
                    "Put the memory card in a card reader and scan it here. Save what you find to a different drive.",
                ),
            ],
            &[
                "Files deleted from an iPhone's internal storage. Each file has its own encryption key, which is destroyed with it.",
                "Files deleted from an Android phone's internal storage, without root access.",
                "Most files deleted from an SSD, because the drive erases them itself.",
            ],
            Some("storage"),
            &[APPLE_PHOTOS, GOOGLE_PHOTOS, WHATSAPP_RESTORE],
        ),
        BrokenPhone => (
            "What you can save depends on whether the phone still turns on and had already trusted a computer.",
            &[
                "If it got wet, turn it off and do not charge it.",
                "Do not reset the phone. That erases it.",
            ],
            &[
                step!(
                    "Remove the memory card",
                    "If the phone has one, scan or copy it with a card reader.",
                ),
                step!(
                    "Look for backups on your computers",
                    "An iPhone backup can be opened here without the phone.",
                ),
                step!(
                    "Check the cloud",
                    "Sign in to iCloud or Google Photos from another device.",
                ),
                step!(
                    "Consider a screen repair",
                    "When only the display is broken, replacing it is usually the surest way to reach the data.",
                ),
            ],
            &[
                "Reading an encrypted phone that does not turn on.",
                "Approving USB debugging or Trust This Computer without a working screen.",
            ],
            Some("backups"),
            &[],
        ),
        LockedOut => (
            "The maker's own account recovery is the way back in. OpenRescue does not remove or bypass locks.",
            &[
                "Do not keep guessing. Too many attempts can disable or erase the phone.",
                "Check whether another device is still signed in to the same account.",
            ],
            &[
                step!(
                    "Recover the account",
                    "Use the official Apple or Google recovery page.",
                ),
                step!(
                    "Open an existing backup",
                    "A backup on your computer can be read here. An encrypted one needs its password.",
                ),
                step!(
                    "Bought it used?",
                    "The previous owner can remove the phone from their account over the web. With a proof of purchase, you can ask Apple itself.",
                ),
                step!(
                    "Reset as a last resort",
                    "The official reset erases the phone. You will still need the account that was signed in on it.",
                ),
            ],
            &[
                "Removing a screen lock and keeping the data.",
                "Bypassing Activation Lock or Factory Reset Protection.",
                "Opening an encrypted backup without its password.",
            ],
            Some("backups"),
            &[APPLE_ACCOUNT, GOOGLE_ACCOUNT, APPLE_PASSCODE, APPLE_LOCK],
        ),
        WontStart => (
            "Many start-up problems can be fixed without losing data, if you avoid the options that erase.",
            &[
                "Charge the phone for an hour with a cable you know works.",
                "Do not choose Restore, Wipe data or Factory reset. They erase the phone.",
            ],
            &[
                step!(
                    "Force a restart",
                    "Follow the button sequence the maker publishes for your model.",
                ),
                step!(
                    "iPhone: choose Update",
                    "In recovery mode, Update reinstalls the system and tries to keep your data. Restore erases it.",
                ),
                step!(
                    "Android: try safe mode",
                    "It starts without the apps you installed, which shows whether one of them is the cause.",
                ),
                step!(
                    "Open your last backup",
                    "If the phone cannot be saved, recover from a backup on this computer.",
                ),
            ],
            &[
                "Guaranteeing that an update keeps the data.",
                "Repairing phone firmware in this version of OpenRescue.",
            ],
            Some("backups"),
            &[APPLE_RESTORE],
        ),
        LostPhone => (
            "Locate and lock the phone first. Then recover your data from a backup or the cloud.",
            &[
                "Mark the phone as lost from another device.",
                "Do not remove it from your account. That turns off its theft protection.",
            ],
            &[
                step!("Locate it", "Use Find My or Find Hub."),
                step!("Contact your carrier", "Ask them to suspend the SIM."),
                step!(
                    "Recover your data",
                    "Open a backup on this computer, or sign in to your cloud account.",
                ),
            ],
            &["Reading data from a phone you do not have, unless it was backed up."],
            Some("backups"),
            &[APPLE_FIND, GOOGLE_FIND],
        ),
        Transfer => (
            "OpenRescue can copy files between an Android phone and this computer, and take files out of an iPhone backup.",
            &["Keep the old phone unchanged until you have checked the new one."],
            &[
                step!(
                    "Android files",
                    "Turn on USB debugging, connect the phone, and copy photos and documents.",
                ),
                step!(
                    "iPhone files",
                    "Make a backup with iTunes or Apple Devices, then open it here and save what you need.",
                ),
                step!(
                    "Whole phone to phone",
                    "Use the maker's own transfer app during set-up. It moves more than any computer program can.",
                ),
            ],
            &[
                "Copying private app data between phones.",
                "Moving WhatsApp chats between iPhone and Android. Use WhatsApp's own transfer.",
            ],
            Some("android"),
            &[],
        ),
        Backup => (
            "Backups made by iTunes, Finder or Apple Devices can be opened here, including damaged ones.",
            &["Copy the backup folder to a second place before anything else."],
            &[
                step!(
                    "Choose the backup",
                    "Backups in the usual folders are listed. Others can be opened by folder.",
                ),
                step!("Enter the password", "Only encrypted backups ask for one."),
                step!(
                    "Save what you need",
                    "Search, preview and save files, messages and contacts.",
                ),
            ],
            &[
                "Opening an encrypted backup without its password. Apple cannot reset it either.",
                "Recovering items that were never in the backup.",
            ],
            Some("backups"),
            &[],
        ),
        Computer => (
            "Save your files before trying to repair Windows. Some repairs make recovery harder.",
            &[
                "If the disk clicks or keeps disconnecting, turn it off. A laboratory has a better chance.",
                "Find your BitLocker recovery key if the drive is encrypted.",
            ],
            &[
                step!(
                    "Connect the drive to a working computer",
                    "Use a USB adapter, then scan it or copy it to an image here.",
                ),
                step!(
                    "Use Windows recovery",
                    "Startup Repair and System Restore are in the Windows Recovery Environment.",
                ),
                step!("Reinstall last", "Do it only after your files are safe."),
            ],
            &[
                "Reading a BitLocker drive without its key.",
                "Repairing Windows itself in this version of OpenRescue.",
            ],
            Some("storage"),
            &[link!(
                "Find a BitLocker recovery key",
                "https://account.microsoft.com/devices/recoverykey",
            )],
        ),
        Unreadable => (
            "A drive that looks empty or asks to be formatted has often lost only its table of contents. The files can still be there.",
            &[
                "Do not format it, even if Windows asks you to.",
                "Do not run CHKDSK or a repair tool before the files are safe. They change the drive.",
                "If it clicks, grinds or keeps disconnecting, turn it off. A laboratory has a better chance.",
            ],
            &[
                step!(
                    "Rule out simple causes",
                    "Try another cable, port and computer. Do not use a hub.",
                ),
                step!(
                    "Copy it to an image",
                    "If the drive is slow or shows errors, copy it first and work on the copy.",
                ),
                step!(
                    "Scan the whole disk",
                    "Choose it under Whole disks and turn on the search for lost partitions.",
                ),
                step!(
                    "Search by content",
                    "If no file system is found, this can still find photos and documents, without their names.",
                ),
                step!(
                    "Format it last",
                    "Do it only after the recovered files open. Do not trust the drive with anything important again.",
                ),
            ],
            &[
                "Files that were overwritten, for example by a full format.",
                "A drive with broken electronics or heads. No program can read that.",
                "An encrypted drive without its password or recovery key.",
            ],
            Some("storage"),
            &[link!(
                "Find a BitLocker recovery key",
                "https://account.microsoft.com/devices/recoverykey",
            )],
        ),
        Hacked => (
            "The services themselves return stolen accounts, for free. Some ransomware can be undone, also for free.",
            &[
                "Use a different device that you trust.",
                "Do not pay anyone who says they can hack the account back. That is a common second scam.",
                "For ransomware, disconnect the computer from the network and keep the encrypted files.",
            ],
            &[
                step!(
                    "Secure your email first",
                    "Whoever has your email can reset everything else. Change its password and sign out other devices.",
                ),
                step!(
                    "Use the official recovery page",
                    "Open it from the buttons below, not from a search result or a message.",
                ),
                step!(
                    "Turn on two-step sign-in",
                    "Do this for your email, bank and social accounts, and never tell anyone the codes.",
                ),
                step!(
                    "Ransomware: look for a free key",
                    "No More Ransom, run with Europol, can tell from an encrypted file whether a free tool exists.",
                ),
                step!(
                    "Look for older copies",
                    "Deleted originals and backups on other drives may survive. Scan them from another computer.",
                ),
            ],
            &[
                "Decrypting files of ransomware for which no key was ever published.",
                "Getting an account back in any way other than through its own service.",
            ],
            Some("storage"),
            &[
                link!(
                    "Google: hacked account",
                    "https://support.google.com/accounts/answer/6294825",
                ),
                APPLE_ACCOUNT,
                link!(
                    "Instagram: hacked account",
                    "https://www.instagram.com/hacked/"
                ),
                link!(
                    "Facebook: hacked account",
                    "https://www.facebook.com/hacked"
                ),
                link!("No More Ransom", "https://www.nomoreransom.org/"),
            ],
        ),
        BeforePaying => (
            "Some of what recovery websites advertise is free elsewhere, and some of it is not possible at all. Two minutes here can save you the money.",
            &[
                "Do not pay yet. A real offer will still be there tomorrow.",
                "Do not share a passcode, a password or a sign-in code.",
            ],
            &[
                step!(
                    "Find out what is possible",
                    "Go back and choose what happened. Each page says what cannot be done, by anyone.",
                ),
                step!(
                    "Try the free ways",
                    "Backups, cloud trash and the maker's own recovery pages cost nothing. Neither does OpenRescue, and it saves everything it finds.",
                ),
                step!(
                    "Know when a laboratory is worth it",
                    "A drive that clicks, was dropped or is not recognised needs one. So does a dead phone with no backup.",
                ),
                step!(
                    "Get it in writing",
                    "Ask for the company's name and address, a diagnosis, a fixed price, what you owe if nothing is recovered, and proof that your files open before the final payment.",
                ),
                step!(
                    "Already paid?",
                    "Ask your bank or card company to reverse the payment. Change every password you shared and remove any remote-control program. Report it to the police or your consumer authority. In the United States that is the FTC.",
                ),
            ],
            &[
                "Removing Activation Lock, except by the owner's account or by Apple.",
                "Bringing back files that an SSD or a phone has already erased.",
                "Opening a properly encrypted backup or drive without its password or key.",
            ],
            None,
            &[
                APPLE_LOCK,
                link!("Report fraud (US)", "https://reportfraud.ftc.gov/"),
                link!(
                    "FTC: refund and recovery scams",
                    "https://consumer.ftc.gov/articles/refund-and-recovery-scams",
                ),
                link!(
                    "FTC: tech support scams",
                    "https://consumer.ftc.gov/articles/how-spot-avoid-and-report-tech-support-scams",
                ),
            ],
        ),
    };
    Plan {
        situation,
        summary,
        first,
        signs: if situation == BeforePaying {
            SIGNS
        } else {
            &[]
        },
        steps,
        limits,
        page,
        links,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_plan_is_complete_and_states_its_limits() {
        for s in Situation::ALL {
            let p = plan(s);
            assert_eq!(p.situation, s);
            assert!(!p.first.is_empty() && !p.steps.is_empty() && !p.limits.is_empty());
            assert!(p.links.iter().all(|l| l.url.starts_with("https://")));
            assert_eq!(p, plan(s));
        }
    }
}
