//! SQLite analysis and deleted-record recovery from raw pages.
//!
//! The reader follows <https://www.sqlite.org/fileformat2.html> and never uses
//! SQLite itself, because opening a database with SQLite can checkpoint, roll
//! back or vacuum away the very remains we are looking for.
//!
//! Every row says where it was found, how it was attributed to a table and how
//! far it can be trusted. See [`Attribution`], [`RowState`] and
//! [`RecoveredRow::uncertain_columns`].

mod engine;
mod export;
mod format;
mod journal;
mod model;
mod pager;
mod scan;
mod schema;

pub use engine::{analyze, recover};
pub use export::{unguard_csv, write_csv, write_json_lines};
pub use model::*;
