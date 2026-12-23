//! Just enough SQL to learn how a table's rows are stored.

use std::collections::HashMap;

use crate::{Affinity, ColumnInfo, TableInfo, Value};

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Word(String),
    Quoted(String),
    Str(String),
    Punct(char),
}

impl Tok {
    fn is(&self, kw: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }
    fn name(&self) -> Option<&str> {
        match self {
            Tok::Word(s) | Tok::Quoted(s) | Tok::Str(s) => Some(s),
            Tok::Punct(_) => None,
        }
    }
}

fn tokens(sql: &str) -> Vec<Tok> {
    let c: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            x if x.is_whitespace() => i += 1,
            '-' if c.get(i + 1) == Some(&'-') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 2;
            }
            q @ ('"' | '`' | '\'' | '[') => {
                let close = if q == '[' { ']' } else { q };
                let mut s = String::new();
                i += 1;
                while i < c.len() {
                    if c[i] == close {
                        if q != '[' && c.get(i + 1) == Some(&close) {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    s.push(c[i]);
                    i += 1;
                }
                i += 1;
                out.push(if q == '\'' {
                    Tok::Str(s)
                } else {
                    Tok::Quoted(s)
                });
            }
            x if x.is_alphanumeric() || x == '_' || x == '$' || x == '.' || !x.is_ascii() => {
                let from = i;
                let number = x.is_ascii_digit() || x == '.';
                while i < c.len()
                    && (c[i].is_alphanumeric()
                        || matches!(c[i], '_' | '$')
                        || !c[i].is_ascii()
                        || number && c[i] == '.')
                {
                    i += 1;
                }
                if i == from {
                    i += 1;
                }
                let word: String = c[from..i].iter().collect();
                out.push(if word == "." {
                    Tok::Punct('.')
                } else {
                    Tok::Word(word)
                });
            }
            x => {
                out.push(Tok::Punct(x));
                i += 1;
            }
        }
    }
    out
}

fn affinity(declared: &str) -> Affinity {
    let t = declared.to_ascii_uppercase();
    let has = |s: &[&str]| s.iter().any(|x| t.contains(x));
    if has(&["INT"]) {
        Affinity::Integer
    } else if has(&["CHAR", "CLOB", "TEXT"]) {
        Affinity::Text
    } else if t.is_empty() || has(&["BLOB"]) {
        Affinity::Blob
    } else if has(&["REAL", "FLOA", "DOUB"]) {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

const CONSTRAINTS: [&str; 11] = [
    "CONSTRAINT",
    "PRIMARY",
    "NOT",
    "NULL",
    "UNIQUE",
    "CHECK",
    "DEFAULT",
    "COLLATE",
    "REFERENCES",
    "GENERATED",
    "AS",
];

/// Moves past one token, or past a whole parenthesised group.
fn skip(t: &[Tok], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < t.len() {
        match t[i] {
            Tok::Punct('(') => depth += 1,
            Tok::Punct(')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
        if depth == 0 {
            break;
        }
    }
    i
}

fn literal(t: &[Tok], a: Affinity) -> Option<Value> {
    let (neg, t) = match t.first()? {
        Tok::Punct('-') => (true, &t[1..]),
        Tok::Punct('+') => (false, &t[1..]),
        _ => (false, t),
    };
    let v = match t.first()? {
        Tok::Str(s) if !neg => Value::Text(s.clone()),
        k if k.is("NULL") => Value::Null,
        k if k.is("TRUE") => Value::Int(1),
        k if k.is("FALSE") => Value::Int(0),
        // An exponent sign splits the number into several tokens; give up.
        Tok::Word(w) if w.bytes().all(|b| b.is_ascii_digit() || b == b'.') => {
            match w.parse::<i64>() {
                Ok(n) => Value::Int(if neg { -n } else { n }),
                Err(_) => {
                    let f: f64 = w.parse().ok()?;
                    Value::Real(if neg { -f } else { f })
                }
            }
        }
        _ => return None,
    };
    // Only defaults that affinity would leave alone are safe to repeat.
    match (&v, a) {
        (Value::Null, _) | (_, Affinity::Blob) => Some(v),
        (Value::Text(_), Affinity::Text) => Some(v),
        (Value::Int(_), Affinity::Integer | Affinity::Numeric | Affinity::Real) => Some(v),
        (Value::Real(_), Affinity::Real) => Some(v),
        _ => None,
    }
}

/// Tokens cost many times the text they came from.
const MAX_SQL: usize = 4 << 20;
const MAX_COLUMNS: usize = 32_767;

/// `None` when the statement is not an ordinary CREATE TABLE we understand.
pub fn parse_table(name: &str, root_page: u32, sql: &str) -> Option<TableInfo> {
    if sql.len() > MAX_SQL {
        return None;
    }
    let t = tokens(sql);
    let mut i = t.iter().position(|k| k.is("TABLE"))?;
    if !t.first()?.is("CREATE") || t[..i].iter().any(|k| k.is("VIRTUAL")) {
        return None;
    }
    i += t[i..].iter().position(|k| *k == Tok::Punct('('))?;
    let close = skip(&t, i);
    if t.get(close - 1) != Some(&Tok::Punct(')')) {
        return None;
    }
    let options = &t[close..];
    let without_rowid = options
        .windows(2)
        .any(|w| w[0].is("WITHOUT") && w[1].is("ROWID"));
    let strict = options.iter().any(|k| k.is("STRICT"));

    let body = &t[i + 1..close - 1];
    let mut items = Vec::new();
    let mut from = 0;
    let mut at = 0;
    while at < body.len() {
        if body[at] == Tok::Punct(',') {
            items.push(&body[from..at]);
            from = at + 1;
        }
        at = skip(body, at);
    }
    items.push(&body[from..]);

    let mut columns: Vec<ColumnInfo> = Vec::new();
    let mut key: Vec<String> = Vec::new();
    let mut alias_blocked = false;
    for item in items {
        let first = item.first()?;
        if ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
            .iter()
            .any(|k| first.is(k))
        {
            let mut j = 0;
            while j < item.len() {
                if item[j].is("PRIMARY") {
                    let open = j + item[j..].iter().position(|k| *k == Tok::Punct('('))?;
                    let list = item.get(open + 1..skip(item, open) - 1)?;
                    key = list
                        .split(|k| *k == Tok::Punct(','))
                        .filter_map(|p| p.first()?.name().map(str::to_string))
                        .collect();
                    break;
                }
                j = skip(item, j);
            }
            continue;
        }
        let col = first.name()?.to_string();
        let mut j = 1;
        let mut words = Vec::new();
        while j < item.len() && !CONSTRAINTS.iter().any(|k| item[j].is(k)) {
            if let Some(w) = item[j].name() {
                words.push(w.to_string());
            }
            j = skip(item, j);
        }
        let declared_type = words.join(" ");
        let affinity = if strict && declared_type.eq_ignore_ascii_case("ANY") {
            Affinity::Blob
        } else {
            affinity(&declared_type)
        };
        let mut c = ColumnInfo {
            name: col,
            declared_type,
            affinity,
            not_null: false,
            rowid_alias: false,
            virtual_generated: false,
            default: Some(Value::Null),
        };
        let is_stored = item.iter().any(|k| k.is("STORED"));
        while j < item.len() {
            let next = item.get(j + 1);
            if item[j].is("PRIMARY") {
                key = vec![c.name.clone()];
                // Documented quirk: DESC here means it is not a row id alias.
                alias_blocked = item.get(j + 2).is_some_and(|k| k.is("DESC"));
            } else if item[j].is("NOT") && next.is_some_and(|k| k.is("NULL")) {
                c.not_null = true;
                j += 1;
            } else if item[j].is("DEFAULT") {
                c.default = literal(&item[j + 1..], affinity);
                j += 1;
            } else if item[j].is("AS") {
                c.virtual_generated = !is_stored;
            }
            j = skip(item, j);
        }
        columns.push(c);
        if columns.len() > MAX_COLUMNS {
            return None;
        }
    }
    if columns.is_empty() {
        return None;
    }

    // Key lists can be as long as the column list, so names are looked up, not
    // searched for.
    let mut by_name = HashMap::new();
    for (n, c) in columns.iter().enumerate() {
        by_name.entry(c.name.to_ascii_lowercase()).or_insert(n);
    }
    let mut stored = vec![false; columns.len()];
    let mut key_at = Vec::new();
    for k in &key {
        let k = *by_name.get(&k.to_ascii_lowercase())?;
        if !std::mem::replace(&mut stored[k], true) {
            key_at.push(k);
        }
    }
    let mut storage_order = Vec::new();
    let mut key_columns = 0;
    if without_rowid {
        if key_at.is_empty() {
            return None;
        }
        for &k in &key_at {
            columns[k].not_null = true;
        }
        key_columns = key_at.len();
        storage_order.clone_from(&key_at);
    } else if let [k] = key_at[..] {
        let c = &mut columns[k];
        c.rowid_alias = !alias_blocked && c.declared_type.eq_ignore_ascii_case("INTEGER");
    }
    if !without_rowid {
        stored.fill(false);
    }
    for (n, c) in columns.iter().enumerate() {
        if !stored[n] && !c.virtual_generated {
            storage_order.push(n);
        }
    }
    Some(TableInfo {
        name: name.to_string(),
        root_page,
        sql: sql.to_string(),
        columns,
        without_rowid,
        dropped: false,
        storage_order,
        key_columns,
    })
}

/// Whether a record could belong to `t`. `strict` also turns away values that
/// are legal but unusual, such as text in an INTEGER column.
pub fn fits(t: &TableInfo, values: &[Value], strict: bool, allow_short: bool) -> bool {
    let n = values.len();
    if t.columns.is_empty() || n == 0 || n > t.storage_order.len() {
        return false;
    }
    if n < t.storage_order.len()
        && !(allow_short
            && t.storage_order[n..].iter().all(|&c| {
                let c = &t.columns[c];
                !c.not_null || c.default != Some(Value::Null)
            }))
    {
        return false;
    }
    values.iter().zip(&t.storage_order).all(|(v, &c)| {
        let c = &t.columns[c];
        match (v, c.affinity) {
            (Value::Null, _) => c.rowid_alias || !c.not_null,
            _ if c.rowid_alias => false,
            (_, Affinity::Blob) => true,
            (Value::Text(_) | Value::Blob(_), Affinity::Text) => true,
            (_, Affinity::Text) => false,
            (Value::Real(_), Affinity::Integer) => !strict,
            (Value::Int(_) | Value::Real(_), _) => true,
            // DATETIME and similar have NUMERIC affinity but usually hold text.
            (Value::Text(_), Affinity::Numeric) => true,
            _ => !strict,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_real_world_definitions() {
        let t = parse_table(
            "m",
            2,
            "CREATE TABLE \"m\" ( -- c, omment\n id INTEGER PRIMARY KEY AUTOINCREMENT, [odd name] VARCHAR(10, 2) NOT NULL DEFAULT 'a,''b',\
             n DECIMAL(5,2) DEFAULT -3, g INT AS (n+1), h INT GENERATED ALWAYS AS (n) STORED, `when` DATETIME DEFAULT CURRENT_TIMESTAMP,\
             CONSTRAINT u UNIQUE (n), CHECK (n > 0))",
        )
        .unwrap();
        let names: Vec<_> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "odd name", "n", "g", "h", "when"]);
        assert!(t.columns[0].rowid_alias && t.columns[1].not_null);
        assert_eq!(t.columns[1].default, Some(Value::Text("a,'b".into())));
        assert_eq!(t.columns[2].default, Some(Value::Int(-3)));
        assert_eq!(t.columns[5].default, None);
        assert_eq!(t.storage_order, [0, 1, 2, 4, 5]);
    }

    #[test]
    fn row_id_alias_rules() {
        let alias = |sql| {
            parse_table("t", 2, sql)
                .unwrap()
                .columns
                .iter()
                .any(|c| c.rowid_alias)
        };
        assert!(alias("CREATE TABLE t(a integer, b, PRIMARY KEY(a DESC))"));
        assert!(!alias("CREATE TABLE t(a INTEGER PRIMARY KEY DESC, b)"));
        assert!(!alias("CREATE TABLE t(a INT PRIMARY KEY, b)"));
        assert!(!alias("CREATE TABLE t(a INTEGER, b, PRIMARY KEY(a, b))"));
    }

    #[test]
    fn without_rowid_order_and_junk() {
        let t = parse_table(
            "x",
            2,
            "CREATE TABLE x(a,b,c,d, PRIMARY KEY(d,b,d)) WITHOUT ROWID",
        )
        .unwrap();
        assert_eq!((t.storage_order, t.key_columns), (vec![3, 1, 0, 2], 2));
        for bad in [
            "",
            "CREATE TABLE",
            "CREATE TABLE t(",
            "CREATE TABLE t()",
            "CREATE VIRTUAL TABLE t USING fts5(a)",
            "((((",
            "CREATE TABLE t(a PRIMARY",
            "CREATE TABLE t(a, PRIMARY KEY(",
        ] {
            let _ = parse_table("t", 1, bad);
        }
    }
}
