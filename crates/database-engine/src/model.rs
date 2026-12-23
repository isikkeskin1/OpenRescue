use rescue_core::Confidence;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoVacuum {
    None,
    Full,
    Incremental,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affinity {
    Integer,
    Numeric,
    Real,
    Text,
    Blob,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub declared_type: String,
    pub affinity: Affinity,
    pub not_null: bool,
    /// The column is another name for the row id (INTEGER PRIMARY KEY).
    pub rowid_alias: bool,
    /// Computed on read, so no value for it exists in the file.
    pub virtual_generated: bool,
    /// The value SQLite supplies for rows older than the column, if it is a
    /// literal we can evaluate.
    pub default: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    pub name: String,
    /// 0 for virtual tables.
    pub root_page: u32,
    pub sql: String,
    /// Empty when the SQL could not be understood.
    pub columns: Vec<ColumnInfo>,
    pub without_rowid: bool,
    /// The definition itself was recovered from deleted schema data.
    pub dropped: bool,
    /// Column index for each position in a stored record.
    pub storage_order: Vec<usize>,
    /// Leading record positions that form the key of a WITHOUT ROWID table.
    pub key_columns: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamagedPage {
    pub page: u32,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalInfo {
    pub header_valid: bool,
    pub committed_frames: u64,
    /// Valid frames after the last commit.
    pub uncommitted_frames: u64,
    /// Frames SQLite would ignore: older generations or failed checksums.
    pub stale_frames: u64,
}

/// What a rollback journal beside the database did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalInfo {
    /// The journal described an unfinished transaction, and rows are given as
    /// they were before it. This is what SQLite would do on opening.
    pub rolled_back: bool,
    pub pages_restored: u64,
    /// False when the journal could not be used in full, so the current state
    /// of the database is in doubt.
    pub reliable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Likelihood {
    Likely,
    Possible,
    Unlikely,
}

/// A heuristic. SQLite does not record whether `secure_delete` was used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outlook {
    pub deleted_rows: Likelihood,
    /// Free space exists and all of it is zero, which is what `secure_delete`
    /// leaves behind. This is evidence, not proof.
    pub looks_securely_deleted: bool,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    /// False when page 1 was unusable and the page size had to be worked out.
    pub header_valid: bool,
    pub page_size: u32,
    pub reserved_bytes: u8,
    pub encoding: Encoding,
    /// Pages in the current database, including committed WAL content.
    pub page_count: u32,
    /// Pages physically present in the main file.
    pub file_pages: u32,
    pub freelist_pages: u32,
    pub freelist_pages_declared: u32,
    pub auto_vacuum: AutoVacuum,
    pub tables: Vec<TableInfo>,
    pub damaged_pages: Vec<DamagedPage>,
    pub wal: Option<WalInfo>,
    /// `None` when no journal was given or it is empty, as after a commit.
    pub journal: Option<JournalInfo>,
    pub outlook: Outlook,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowState {
    Live,
    Deleted,
    /// The row id (or key) is in use with other values. Either the row was
    /// updated, or it was deleted and its id was used again.
    Superseded,
    /// The row was found, but damage or an unfinished transaction means we
    /// cannot tell whether it was deleted.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalStatus {
    Committed,
    Uncommitted,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundIn {
    BTree,
    /// A leaf page that no table reaches and the freelist does not list.
    OrphanPage,
    /// A page whose own structure is broken.
    DamagedPage,
    FreelistPage,
    Freeblock,
    Unallocated,
    /// A page after the logical end of the database.
    BeyondEnd,
    /// The main file's copy of a page that the WAL has replaced.
    ReplacedPage,
    /// The main file's copy of a page that an unfinished transaction wrote and
    /// the rollback journal has undone.
    UncommittedPage,
    WalFrame {
        /// Zero-based position in the WAL.
        frame: u64,
        status: WalStatus,
    },
}

/// Why a row carries the table name it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    /// The table's own b-tree holds the cell or the freeblock it was in.
    Tree,
    /// Found on a page that now belongs to this table, and the shape fits.
    /// The page may have had another owner before.
    Page,
    /// Inferred only from column count and types.
    Inferred,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecoveredRow {
    pub table: Option<String>,
    pub attribution: Attribution,
    pub rowid: Option<i64>,
    /// In declared column order when the table is known.
    pub values: Vec<Value>,
    /// Indexes into `values` that are missing, cut short or not certain.
    pub uncertain_columns: Vec<usize>,
    pub state: RowState,
    pub found_in: FoundIn,
    pub page: u32,
    pub confidence: Confidence,
    pub notes: Vec<String>,
}

/// Files SQLite keeps beside a database. Leaving one out when it exists can
/// make old or uncommitted content look current.
#[derive(Clone, Copy, Default)]
pub struct Sidecars<'a> {
    /// `<database>-wal`
    pub wal: Option<&'a dyn rescue_core::Source>,
    /// `<database>-journal`
    pub journal: Option<&'a dyn rescue_core::Source>,
}

#[derive(Debug, Clone)]
pub struct RecoverOptions {
    pub include_live: bool,
    pub max_rows: usize,
    /// Approximate limit on memory held by returned rows.
    pub max_bytes: u64,
}

impl Default for RecoverOptions {
    fn default() -> Self {
        Self {
            include_live: true,
            max_rows: 5_000_000,
            max_bytes: 1 << 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recovery {
    pub analysis: Analysis,
    pub rows: Vec<RecoveredRow>,
    /// Copies equal to a live row or to a row already returned. A deleted row
    /// whose content equals another row's cannot be told from a stale copy.
    pub duplicates_removed: u64,
    /// A limit in [`RecoverOptions`] was reached.
    pub truncated: bool,
    /// Limits and problems specific to this recovery, in plain language.
    pub warnings: Vec<String>,
}
