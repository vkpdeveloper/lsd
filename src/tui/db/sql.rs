//! Just enough of SQL to complete it: a tokenizer that takes half-typed input,
//! the statement under the cursor, and what fits where the cursor is.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A name or a keyword.
    Word,
    /// A name in double quotes, backticks or brackets.
    Quoted,
    Str,
    Num,
    /// `?`, `:name`, `@name`, `$name`.
    Param,
    Punct(char),
    /// Every other operator: `||`, `<=`, `->>` and the like.
    Op,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

impl Token {
    pub fn text<'a>(&self, src: &'a str) -> &'a str {
        &src[self.start..self.end]
    }

    fn is(&self, src: &str, word: &str) -> bool {
        self.kind == Kind::Word && self.text(src).eq_ignore_ascii_case(word)
    }

    fn is_name(&self) -> bool {
        matches!(self.kind, Kind::Word | Kind::Quoted)
    }
}

/// Tokens of `src`, without spaces and comments. Unfinished strings, quotes
/// and comments run to the end, so half-typed SQL still tokenizes.
pub fn tokens(src: &str) -> Vec<Token> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    // Up to and past the first `close` after `from`, or the end.
    let until = |from: usize, close: &[u8]| {
        let mut j = from;
        while j < b.len() {
            if b[j..].starts_with(close) {
                return j + close.len();
            }
            j += 1;
        }
        b.len()
    };
    // Past a quoted run where doubling the quote escapes it.
    let quoted = |from: usize, q: u8| {
        let mut j = from + 1;
        while j < b.len() {
            if b[j] == q {
                if b.get(j + 1) == Some(&q) {
                    j += 2;
                    continue;
                }
                return j + 1;
            }
            j += 1;
        }
        b.len()
    };
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    while i < b.len() {
        let c = b[i];
        let start = i;
        let kind = match c {
            c if c.is_ascii_whitespace() => {
                i += 1;
                continue;
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                i = until(i, b"\n");
                continue;
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = until(i + 2, b"*/");
                continue;
            }
            b'\'' => {
                i = quoted(i, b'\'');
                Kind::Str
            }
            b'x' | b'X' if b.get(i + 1) == Some(&b'\'') => {
                i = quoted(i + 1, b'\'');
                Kind::Str
            }
            b'"' | b'`' => {
                i = quoted(i, c);
                Kind::Quoted
            }
            b'[' => {
                i = until(i, b"]");
                Kind::Quoted
            }
            b'0'..=b'9' => {
                i += 1;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.' || b[i] == b'_')
                {
                    // An exponent's sign.
                    if matches!(b[i], b'e' | b'E') && matches!(b.get(i + 1), Some(b'+' | b'-')) {
                        i += 1;
                    }
                    i += 1;
                }
                Kind::Num
            }
            b'.' if b.get(i + 1).is_some_and(u8::is_ascii_digit) => {
                i += 1;
                while i < b.len() && b[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                Kind::Num
            }
            b'?' | b':' | b'@' | b'$' => {
                i += 1;
                while i < b.len() && word(b[i]) {
                    i += 1;
                }
                Kind::Param
            }
            c if word(c) => {
                while i < b.len() && word(b[i]) {
                    i += 1;
                }
                Kind::Word
            }
            b'(' | b')' | b',' | b';' | b'.' | b'*' => {
                i += 1;
                Kind::Punct(c as char)
            }
            _ => {
                i += 1;
                while i < b.len() && b"|<>=!-".contains(&b[i]) && b"|<>=!-".contains(&c) {
                    i += 1;
                }
                // Past a multibyte character.
                while !src.is_char_boundary(i) {
                    i += 1;
                }
                Kind::Op
            }
        };
        out.push(Token {
            kind,
            start,
            end: i,
        });
    }
    out
}

/// Statements as ranges of `toks`, split at semicolons. A trigger's body
/// keeps its own semicolons, between BEGIN and END.
pub fn statements(src: &str, toks: &[Token]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut trigger = false;
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate() {
        if i == start {
            trigger = false;
        }
        if t.is(src, "trigger") && toks.get(start).is_some_and(|f| f.is(src, "create")) {
            trigger = true;
        }
        if trigger && (t.is(src, "begin") || (depth > 0 && t.is(src, "case"))) {
            depth += 1;
        } else if trigger && depth > 0 && t.is(src, "end") {
            depth -= 1;
        }
        if t.kind == Kind::Punct(';') && depth == 0 {
            if start < i {
                out.push(start..i);
            }
            start = i + 1;
        }
    }
    if start < toks.len() {
        out.push(start..toks.len());
    }
    out
}

/// Bytes of the statement under `cursor`: the one it is in or just after,
/// else the next one.
pub fn statement_at(src: &str, cursor: usize) -> Option<Range<usize>> {
    let toks = tokens(src);
    let stmts = statements(src, &toks);
    let bytes = |r: &Range<usize>| toks[r.start].start..toks[r.end - 1].end;
    stmts
        .iter()
        .rev()
        .find(|r| toks[r.start].start <= cursor)
        .or_else(|| stmts.first())
        .map(bytes)
}

/// What fits at the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// Tables and views: after FROM, JOIN, INTO, UPDATE, TABLE.
    Tables,
    /// The columns of one table, by name or alias: after `x.`, or in
    /// `INSERT INTO t (`.
    Columns(String),
    /// Expressions: columns of the tables in scope first, then functions.
    Exprs,
    /// Keywords, at the start of a statement or after a table's name.
    Keywords,
}

/// A table the statement reads or writes, and its alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub table: String,
    pub alias: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Context {
    /// The part of a name typed so far, which a completion replaces.
    pub word: Range<usize>,
    pub want: Want,
    pub scope: Vec<Source>,
    /// Names from WITH, usable like tables.
    pub ctes: Vec<String>,
}

const TABLE_WORDS: &[&str] = &["from", "join", "into", "update", "table", "view"];
const EXPR_WORDS: &[&str] = &[
    "select",
    "where",
    "on",
    "set",
    "by",
    "having",
    "and",
    "or",
    "not",
    "case",
    "when",
    "then",
    "else",
    "returning",
    "values",
    "using",
    "distinct",
    "all",
    "in",
    "like",
    "glob",
    "between",
    "is",
];

/// What fits at byte `cursor` of `src`.
pub fn context(src: &str, cursor: usize) -> Context {
    let toks = tokens(src);
    let stmts = statements(src, &toks);
    // The last statement that starts before the cursor, unless its
    // semicolon is before the cursor too.
    let stmt = stmts
        .iter()
        .rev()
        .find(|r| toks[r.start].start <= cursor)
        .filter(|r| toks.get(r.end).is_none_or(|semi| cursor <= semi.start))
        .cloned()
        .unwrap_or_else(|| {
            let i = toks.partition_point(|t| t.end <= cursor);
            i..i
        });
    let toks = &toks[stmt];

    // The name being typed ends at the cursor.
    let typing = toks
        .iter()
        .position(|t| t.start < cursor && cursor <= t.end && t.is_name());
    let word = match typing {
        Some(i) => toks[i].start..cursor,
        None => cursor..cursor,
    };
    let before = &toks[..typing.unwrap_or_else(|| toks.partition_point(|t| t.end <= cursor))];
    let (scope, ctes) = sources(src, toks);
    Context {
        word,
        want: want(src, before),
        scope,
        ctes,
    }
}

fn want(src: &str, before: &[Token]) -> Want {
    let Some(last) = before.last() else {
        return Want::Keywords;
    };
    if last.kind == Kind::Punct('.') {
        return match before.len().checked_sub(2).map(|i| before[i]) {
            Some(t) if t.is_name() => Want::Columns(unquote(t.text(src))),
            _ => Want::Exprs,
        };
    }
    if TABLE_WORDS.iter().any(|w| last.is(src, w)) {
        return Want::Tables;
    }
    // `CREATE INDEX i ON t`: ON names a table here.
    if last.is(src, "on") && before.len() >= 3 && before[before.len() - 3].is(src, "index") {
        return Want::Tables;
    }
    // Back to the keyword that rules this spot, skipping whole parentheses.
    let mut depth = 0usize;
    for (i, t) in before.iter().enumerate().rev() {
        match t.kind {
            Kind::Punct(')') => depth += 1,
            Kind::Punct('(') if depth > 0 => depth -= 1,
            Kind::Punct('(') => {
                // `INSERT INTO t (` and `CREATE INDEX i ON t (` list t's columns.
                let prev = |n: usize| i.checked_sub(n).map(|j| before[j]);
                if let (Some(name), Some(kw)) = (prev(1), prev(2))
                    && name.is_name()
                    && (kw.is(src, "into") || kw.is(src, "on"))
                {
                    return Want::Columns(unquote(name.text(src)));
                }
                if prev(1).is_some_and(|p| p.is(src, "using")) {
                    return Want::Exprs;
                }
            }
            Kind::Word if depth == 0 => {
                let w = t.text(src);
                if TABLE_WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)) {
                    // After a table's name or alias comes a keyword, after a
                    // comma in FROM another table.
                    return if last.kind == Kind::Punct(',') {
                        Want::Tables
                    } else {
                        Want::Keywords
                    };
                }
                if EXPR_WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)) {
                    return Want::Exprs;
                }
            }
            _ => {}
        }
    }
    Want::Keywords
}

/// The tables a statement names after FROM, JOIN, UPDATE and INTO, with
/// their aliases, and the names its WITH clause defines.
fn sources(src: &str, toks: &[Token]) -> (Vec<Source>, Vec<String>) {
    let mut scope = Vec::new();
    let mut ctes = Vec::new();
    // `WITH a AS (...), b(x) AS (...)`
    if toks.first().is_some_and(|t| t.is(src, "with")) {
        let mut i = 1;
        if toks.get(i).is_some_and(|t| t.is(src, "recursive")) {
            i += 1;
        }
        while let Some(name) = toks.get(i).filter(|t| t.is_name()) {
            ctes.push(unquote(name.text(src)));
            // Past AS and the parenthesized body to a comma, or stop.
            let mut depth = 0usize;
            i += 1;
            while let Some(t) = toks.get(i) {
                match t.kind {
                    Kind::Punct('(') => depth += 1,
                    Kind::Punct(')') => depth = depth.saturating_sub(1),
                    Kind::Punct(',') if depth == 0 => break,
                    Kind::Word if depth == 0 && !t.is(src, "as") && !t.is(src, "materialized") => {
                        break;
                    }
                    _ => {}
                }
                i += 1;
            }
            if toks.get(i).is_none_or(|t| t.kind != Kind::Punct(',')) {
                break;
            }
            i += 1;
        }
    }

    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        i += 1;
        if !["from", "join", "update", "into"]
            .iter()
            .any(|w| t.is(src, w))
        {
            continue;
        }
        // A list of tables after FROM; one table after the others.
        while let Some(name) = toks
            .get(i)
            .filter(|t| t.is_name() && !is_keyword(t.text(src)))
        {
            i += 1;
            let mut table = unquote(name.text(src));
            // `schema.table`
            if toks.get(i).is_some_and(|t| t.kind == Kind::Punct('.'))
                && let Some(n) = toks.get(i + 1).filter(|t| t.is_name())
            {
                table = unquote(n.text(src));
                i += 2;
            }
            if toks.get(i).is_some_and(|t| t.is(src, "as")) {
                i += 1;
            }
            let alias = toks
                .get(i)
                .filter(|t| t.is_name() && !is_keyword(t.text(src)))
                .map(|t| unquote(t.text(src)));
            if alias.is_some() {
                i += 1;
            }
            scope.push(Source { table, alias });
            if !(t.is(src, "from") && toks.get(i).is_some_and(|t| t.kind == Kind::Punct(','))) {
                break;
            }
            i += 1;
        }
    }
    (scope, ctes)
}

/// A name as typed, without its quotes.
pub fn unquote(s: &str) -> String {
    let b = s.as_bytes();
    match b.first() {
        Some(&q @ (b'"' | b'`')) => {
            let inner = s[1..].strip_suffix(q as char).unwrap_or(&s[1..]);
            let q = q as char;
            inner.replace(&format!("{q}{q}"), &q.to_string())
        }
        Some(b'[') => s[1..].strip_suffix(']').unwrap_or(&s[1..]).to_string(),
        _ => s.to_string(),
    }
}

/// A name as SQL, in double quotes when it needs them.
pub fn quote(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !is_keyword(name);
    if plain {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

pub fn is_keyword(word: &str) -> bool {
    KEYWORDS.iter().any(|k| k.eq_ignore_ascii_case(word))
}

/// SQLite's keywords.
pub const KEYWORDS: &[&str] = &[
    "ABORT",
    "ACTION",
    "ADD",
    "AFTER",
    "ALL",
    "ALTER",
    "ALWAYS",
    "ANALYZE",
    "AND",
    "AS",
    "ASC",
    "ATTACH",
    "AUTOINCREMENT",
    "BEFORE",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASCADE",
    "CASE",
    "CAST",
    "CHECK",
    "COLLATE",
    "COLUMN",
    "COMMIT",
    "CONFLICT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "CURRENT",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "CURRENT_TIMESTAMP",
    "DATABASE",
    "DEFAULT",
    "DEFERRABLE",
    "DEFERRED",
    "DELETE",
    "DESC",
    "DETACH",
    "DISTINCT",
    "DO",
    "DROP",
    "EACH",
    "ELSE",
    "END",
    "ESCAPE",
    "EXCEPT",
    "EXCLUDE",
    "EXCLUSIVE",
    "EXISTS",
    "EXPLAIN",
    "FAIL",
    "FILTER",
    "FIRST",
    "FOLLOWING",
    "FOR",
    "FOREIGN",
    "FROM",
    "FULL",
    "GENERATED",
    "GLOB",
    "GROUP",
    "GROUPS",
    "HAVING",
    "IF",
    "IGNORE",
    "IMMEDIATE",
    "IN",
    "INDEX",
    "INDEXED",
    "INITIALLY",
    "INNER",
    "INSERT",
    "INSTEAD",
    "INTERSECT",
    "INTO",
    "IS",
    "ISNULL",
    "JOIN",
    "KEY",
    "LAST",
    "LEFT",
    "LIKE",
    "LIMIT",
    "MATCH",
    "MATERIALIZED",
    "NATURAL",
    "NO",
    "NOT",
    "NOTHING",
    "NOTNULL",
    "NULL",
    "NULLS",
    "OF",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OTHERS",
    "OUTER",
    "OVER",
    "PARTITION",
    "PLAN",
    "PRAGMA",
    "PRECEDING",
    "PRIMARY",
    "QUERY",
    "RAISE",
    "RANGE",
    "RECURSIVE",
    "REFERENCES",
    "REGEXP",
    "REINDEX",
    "RELEASE",
    "RENAME",
    "REPLACE",
    "RESTRICT",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "ROW",
    "ROWS",
    "SAVEPOINT",
    "SELECT",
    "SET",
    "TABLE",
    "TEMP",
    "TEMPORARY",
    "THEN",
    "TIES",
    "TO",
    "TRANSACTION",
    "TRIGGER",
    "UNBOUNDED",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VACUUM",
    "VALUES",
    "VIEW",
    "VIRTUAL",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
    "WITHOUT",
];

/// The table a write statement changes, for refreshing it afterwards.
pub fn written_table(src: &str) -> Option<String> {
    let toks = tokens(src);
    let i = toks.iter().position(|t| {
        ["into", "update", "from", "table"]
            .iter()
            .any(|w| t.is(src, w))
    })?;
    let mut name = toks.get(i + 1).filter(|t| t.is_name())?;
    if name.is(src, "or") {
        // UPDATE OR REPLACE t
        name = toks.get(i + 3).filter(|t| t.is_name())?;
    }
    if toks.get(i + 2).is_some_and(|t| t.kind == Kind::Punct('.')) {
        name = toks.get(i + 3).filter(|t| t.is_name())?;
    }
    Some(unquote(name.text(src)))
}

/// How well `name` matches what was typed: 0 for a prefix, 1 for the typed
/// letters in order from the same first letter, None for no match. Case is
/// ignored.
pub fn score(typed: &str, name: &str) -> Option<u8> {
    if typed.is_empty() {
        return Some(0);
    }
    let lower = |c: char| c.to_ascii_lowercase();
    let mut t = typed.chars().map(lower).peekable();
    let mut n = name.chars().map(lower).peekable();
    if t.peek() != n.peek() {
        return None;
    }
    let prefix = name.len() >= typed.len()
        && name.is_char_boundary(typed.len())
        && name[..typed.len()].eq_ignore_ascii_case(typed);
    if prefix {
        return Some(0);
    }
    for c in t {
        n.by_ref().find(|&x| x == c)?;
    }
    Some(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The context at the `|` in `sql`.
    fn at(sql: &str) -> Context {
        let cursor = sql.find('|').unwrap();
        context(&sql.replace('|', ""), cursor)
    }

    fn src(table: &str, alias: Option<&str>) -> Source {
        Source {
            table: table.into(),
            alias: alias.map(Into::into),
        }
    }

    #[test]
    fn tables_after_from_join_into_update() {
        for sql in [
            "SELECT * FROM |",
            "select * from us|",
            "SELECT * FROM a JOIN |",
            "SELECT * FROM a, |",
            "INSERT INTO |",
            "UPDATE |",
            "DELETE FROM u|",
            "DROP TABLE |",
            "CREATE INDEX i ON |",
            "SELECT 1; SELECT * FROM |",
        ] {
            assert_eq!(at(sql).want, Want::Tables, "{sql}");
        }
    }

    #[test]
    fn keywords_after_a_table_and_at_the_start() {
        for sql in [
            "|",
            "SEL|",
            "SELECT * FROM users |",
            "SELECT * FROM users u |",
            "SELECT 1; |",
        ] {
            assert_eq!(at(sql).want, Want::Keywords, "{sql}");
        }
    }

    #[test]
    fn columns_after_a_dot_and_in_insert_lists() {
        assert_eq!(
            at("SELECT u.| FROM users u").want,
            Want::Columns("u".into())
        );
        assert_eq!(
            at("SELECT \"my t\".na| FROM \"my t\"").want,
            Want::Columns("my t".into())
        );
        assert_eq!(
            at("INSERT INTO orders (id, |").want,
            Want::Columns("orders".into())
        );
        assert_eq!(at("CREATE INDEX i ON t (|").want, Want::Columns("t".into()));
    }

    #[test]
    fn expressions_in_clauses() {
        for sql in [
            "SELECT |",
            "SELECT id, | FROM users",
            "SELECT * FROM users WHERE |",
            "SELECT * FROM users WHERE id = 1 AND na|",
            "SELECT * FROM a JOIN b ON |",
            "SELECT * FROM a ORDER BY |",
            "SELECT * FROM a GROUP BY x HAVING |",
            "UPDATE users SET |",
            "SELECT count(|) FROM users",
            "SELECT * FROM a WHERE id IN (SELECT | FROM b)",
            "INSERT INTO t VALUES (|",
        ] {
            assert_eq!(at(sql).want, Want::Exprs, "{sql}");
        }
    }

    #[test]
    fn finds_tables_aliases_and_ctes_in_scope() {
        let c = at("SELECT | FROM users AS u, items JOIN main.orders o ON o.uid = u.id");
        assert_eq!(
            c.scope,
            [
                src("users", Some("u")),
                src("items", None),
                src("orders", Some("o")),
            ]
        );
        let c = at("UPDATE \"Order Lines\" SET |");
        assert_eq!(c.scope, [src("Order Lines", None)]);
        let c = at("WITH recent(id) AS (SELECT 1), top AS (SELECT 2) SELECT | FROM recent r");
        assert_eq!(c.ctes, ["recent", "top"]);
        assert_eq!(c.scope, [src("recent", Some("r"))]);
        // Only the statement under the cursor counts.
        let c = at("SELECT * FROM a; SELECT | FROM b");
        assert_eq!(c.scope, [src("b", None)]);
    }

    #[test]
    fn the_word_being_typed_is_replaced() {
        let sql = "SELECT na FROM users";
        assert_eq!(context(sql, 9).word, 7..9);
        assert_eq!(context(sql, 7).word, 7..7);
        let c = at("SELECT u.na| FROM users u");
        assert_eq!(c.word, 9..11);
        assert_eq!(c.want, Want::Columns("u".into()));
    }

    #[test]
    fn half_typed_sql_still_tokenizes() {
        // An unfinished string or comment runs to the end.
        assert_eq!(at("SELECT 'abc FROM |").want, Want::Exprs);
        let toks = tokens("SELECT /* open");
        assert_eq!(toks.len(), 1);
        assert_eq!(
            at("SELECT * FROM t WHERE a = 'x;y' AND |").want,
            Want::Exprs
        );
    }

    #[test]
    fn picks_the_statement_under_the_cursor() {
        let sql = "select 1;\nselect 2 ; -- note\n";
        assert_eq!(statement_at(sql, 0), Some(0..8));
        assert_eq!(statement_at(sql, 9), Some(0..8));
        assert_eq!(statement_at(sql, 12), Some(10..18));
        assert_eq!(statement_at(sql, sql.len()), Some(10..18));
        let trigger = "CREATE TRIGGER t AFTER INSERT ON a BEGIN UPDATE b SET x = CASE WHEN 1 THEN 2 END; DELETE FROM c; END; SELECT 1";
        let toks = tokens(trigger);
        assert_eq!(statements(trigger, &toks).len(), 2);
    }

    #[test]
    fn scores_prefixes_before_fuzzy_matches() {
        assert_eq!(score("us", "users"), Some(0));
        assert_eq!(score("US", "users"), Some(0));
        assert_eq!(score("crat", "created_at"), Some(1));
        assert_eq!(score("ca", "created_at"), Some(1));
        assert_eq!(score("at", "created_at"), None);
        assert_eq!(score("", "x"), Some(0));
    }

    #[test]
    fn quotes_names_that_need_it() {
        assert_eq!(quote("users"), "users");
        assert_eq!(quote("Order Lines"), "\"Order Lines\"");
        assert_eq!(quote("order"), "\"order\"");
        assert_eq!(quote("a\"b"), "\"a\"\"b\"");
        assert_eq!(unquote("\"a\"\"b\""), "a\"b");
        assert_eq!(unquote("[x y]"), "x y");
    }

    #[test]
    fn finds_the_table_a_write_changes() {
        assert_eq!(
            written_table("INSERT INTO users VALUES (1)").as_deref(),
            Some("users")
        );
        assert_eq!(
            written_table("update \"a b\" set x=1").as_deref(),
            Some("a b")
        );
        assert_eq!(
            written_table("UPDATE OR IGNORE t SET x=1").as_deref(),
            Some("t")
        );
        assert_eq!(written_table("DELETE FROM main.t").as_deref(), Some("t"));
    }
}
