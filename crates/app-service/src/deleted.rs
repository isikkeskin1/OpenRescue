//! Deleted messages that are still inside the databases of a backup.

use crate::backup::{Rows, utc};
use crate::database::{LIMITS, place, uncertain};
use crate::query::confidence_key;
use crate::{Ctx, Result};
use backup_engine::{Backup, BackupError, ChatApp, ChatDatabase, apple_time, formatted_text};
use database_engine::{RecoverOptions, RecoveredRow, RowState, Sidecars, Value, recover};
use rescue_core::{FileSource, Source};
use std::collections::HashSet;

/// Column names of one app.
struct Layout {
    text: &'static str,
    /// Formatted text, used when the plain column is empty.
    rich: Option<&'static str>,
    date: &'static str,
    from_me: &'static str,
    /// Key into [`ChatDatabase::names`].
    who: &'static str,
    title: &'static str,
}

const fn layout(app: ChatApp) -> Layout {
    match app {
        ChatApp::Messages => Layout {
            text: "text",
            rich: Some("attributedBody"),
            date: "date",
            from_me: "is_from_me",
            who: "handle_id",
            title: "Messages",
        },
        ChatApp::Whatsapp => Layout {
            text: "ZTEXT",
            rich: None,
            date: "ZMESSAGEDATE",
            from_me: "ZISFROMME",
            who: "ZCHATSESSION",
            title: "WhatsApp",
        },
    }
}

fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Int(n) => Some(*n as f64),
        Value::Real(n) => Some(*n),
        _ => None,
    }
}

/// Adds rows and returns warnings.
pub(crate) fn messages(
    b: &Backup,
    rows: &mut Rows,
    ctx: &Ctx,
) -> std::result::Result<Vec<String>, Failure> {
    let copies = b.chat_databases(&ctx.stage("Copying the message databases", false))?;
    let mut warnings = vec![
        "This list is rarely complete, and finding none is common. iPhones often wipe or \
         overwrite deleted messages. A backup made before the deletion is a much better source."
            .to_string(),
    ];
    for copy in &copies {
        warnings.extend(search(copy, rows, ctx)?);
    }
    Ok(warnings)
}

/// Keeps the two kinds of error apart until the caller words them.
pub(crate) enum Failure {
    Backup(BackupError),
    Other(crate::Fault),
}

impl From<BackupError> for Failure {
    fn from(e: BackupError) -> Self {
        Self::Backup(e)
    }
}

impl From<crate::Fault> for Failure {
    fn from(e: crate::Fault) -> Self {
        Self::Other(e)
    }
}

fn search(copy: &ChatDatabase, rows: &mut Rows, ctx: &Ctx) -> Result<Vec<String>> {
    let l = layout(copy.app);
    let db = FileSource::open(&copy.path)?;
    let wal = copy.wal.as_ref().map(FileSource::open).transpose()?;
    let options = RecoverOptions {
        include_live: false,
        ..LIMITS
    };
    let found = recover(
        &db,
        Sidecars {
            wal: wal.as_ref().map(|w| w as &dyn Source),
            journal: None,
        },
        &options,
        &ctx.stage("Searching for deleted messages", false),
    )?;
    let table = copy.app.table();
    let mut warnings = Vec::new();
    let Some(info) = found.analysis.tables.iter().find(|t| t.name == table) else {
        return Ok(vec![format!(
            "The {} database is too damaged to tell its messages apart. Save it and open it under \
             Databases.",
            l.title
        )]);
    };
    let column = |name: &str| {
        let mut all = info.columns.iter();
        all.position(|c| c.name.eq_ignore_ascii_case(name))
    };
    let at = [l.text, l.date, l.from_me, l.who].map(column);
    let rich = l.rich.and_then(column);
    let get =
        |row: &'_ RecoveredRow, i: Option<usize>| -> Option<Value> { row.values.get(i?).cloned() };

    let (mut seen, mut silent, mut unsorted) = (HashSet::new(), 0u64, 0u64);
    for row in &found.rows {
        match row.table.as_deref() {
            Some(t) if t == table => {}
            None => {
                unsorted += 1;
                continue;
            }
            Some(_) => continue,
        }
        let text = match get(row, at[0]) {
            Some(Value::Text(s)) if !s.is_empty() => Some(s),
            _ => match get(row, rich) {
                Some(Value::Blob(b)) => formatted_text(&b),
                _ => None,
            },
        };
        let text = text.map(|s| s.replace('\u{fffc}', "").trim().to_string());
        let Some(text) = text.filter(|s| !s.is_empty()) else {
            silent += u64::from(row.state != RowState::Superseded);
            continue;
        };
        // Marking a message as read leaves an old copy of it behind.
        if row.rowid.is_some_and(|id| copy.is_live(id, &text))
            || !seen.insert((row.rowid, text.clone()))
        {
            continue;
        }
        let date = number(get(row, at[1]).as_ref()).and_then(apple_time);
        let mine = number(get(row, at[2]).as_ref()).map(|n| n == 1.0);
        let who = number(get(row, at[3]).as_ref()).and_then(|n| copy.names.get(&(n as i64)));
        let who = who.cloned().unwrap_or_default();
        let mut notes = row.notes.clone();
        notes.extend(uncertain(row));
        if row.state == RowState::Superseded {
            notes.push("An earlier text of a message that was edited or replaced.".into());
        }
        rows.add(
            "deleted messages",
            l.title.into(),
            text.chars().take(120).collect(),
            date,
            notes,
            vec![
                ("date", utc(date)),
                ("app", l.title.into()),
                ("conversation", who),
                (
                    "direction",
                    match mine {
                        Some(true) => "sent".into(),
                        Some(false) => "received".into(),
                        None => String::new(),
                    },
                ),
                ("text", text),
            ],
        );
        let it = rows.last();
        it.state = match row.state {
            RowState::Superseded => "superseded",
            RowState::Unknown | RowState::Live => "unknown",
            RowState::Deleted => "deleted",
        };
        it.confidence = confidence_key(row.confidence);
        it.method = place(row.found_in).into();
        if !row.uncertain_columns.is_empty() {
            it.integrity = "partial";
        }
    }
    if silent > 0 {
        warnings.push(format!(
            "{}: {silent} more deleted messages were found without any readable text.",
            l.title
        ));
    }
    if unsorted > 0 {
        warnings.push(format!(
            "{}: {unsorted} deleted rows could not be matched to a table. To see them, save the \
             database and open it under Databases.",
            l.title
        ));
    }
    if found.analysis.outlook.looks_securely_deleted {
        warnings.push(format!(
            "{}: free space in the database is all zeros, so deleted messages were wiped.",
            l.title
        ));
    }
    if found.truncated {
        warnings.push(format!("{}: the list is cut short.", l.title));
    }
    Ok(warnings)
}
