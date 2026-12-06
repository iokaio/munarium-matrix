// SPDX-License-Identifier: Apache-2.0
//! Pure rendering for sealed query-document sections.

use crate::derivation::ComputedDerivation;
use crate::result::TypedResult;
use std::collections::BTreeMap;
use std::fmt::Write;

pub const QUERY_DOCUMENT_RENDER_VERSION: &str = "query-documents@2";

/// Verify the predicate in the compiler's executable statement, mapping its
/// positional placeholders back to the declared parameter names.
pub fn compiled_history_predicate(
    statement: &str,
    field: &str,
    names: &[String],
    parameter_order: &[String],
) -> bool {
    compiled_history_sources_compare_to_slice(
        statement,
        field,
        &BTreeMap::new(),
        names,
        parameter_order,
    )
}

/// Conservatively recognize a direct effective-time comparison in a reviewed
/// statement. The ordinary dialect compiler must still accept the statement
/// before it can execute. Strings and comments never count as identifiers.
pub fn history_field_compares_to_slice(statement: &str, field: &str, names: &[String]) -> bool {
    history_predicate(statement, field, &BTreeMap::new(), names, false)
}

/// Check a reviewed statement against every declared source field.
pub fn history_sources_compare_to_slice(
    statement: &str,
    field: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
) -> bool {
    history_predicate(statement, field, fields, names, false)
}

/// Apply the same source-scoped guard to the executable statement.
pub fn compiled_history_sources_compare_to_slice(
    statement: &str,
    field: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
    parameter_order: &[String],
) -> bool {
    use sqlparser::dialect::GenericDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};
    let Ok(tokens) = Tokenizer::new(&GenericDialect {}, statement).tokenize() else {
        return false;
    };
    let mut index = 0;
    let mut normalized = Vec::new();
    for token in tokens {
        let name = match &token {
            Token::Placeholder(value) if value == "?" => {
                let value = parameter_order.get(index);
                index += 1;
                value
            }
            Token::Placeholder(value) if value.starts_with('$') => value[1..]
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| parameter_order.get(n)),
            _ => {
                normalized.push(token.to_string());
                continue;
            }
        };
        let Some(name) = name else {
            return false;
        };
        normalized.push(format!(":{name}"));
    }
    history_predicate(&normalized.join(" "), field, fields, names, true)
}

fn history_predicate(
    statement: &str,
    field: &str,
    fields: &BTreeMap<String, String>,
    names: &[String],
    compiled: bool,
) -> bool {
    use sqlparser::dialect::GenericDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};
    let Ok(tokens) = Tokenizer::new(&GenericDialect {}, statement).tokenize() else {
        return false;
    };
    let tokens: Vec<_> = tokens
        .into_iter()
        .filter(|t| !matches!(t, Token::Whitespace(_)))
        .collect();
    let kw = |t: &Token, n: &str| matches!(t, Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(n));
    let word = |t: &Token| match t {
        Token::Word(w) if compiled || w.quote_style.is_none() => Some(w.value.clone()),
        _ => None,
    };
    // A single flat SELECT scope is required. Do not infer the scope of nested queries.
    if tokens.iter().filter(|t| kw(t, "select")).count() != 1
        || tokens.first().is_none_or(|t| !kw(t, "select"))
        || tokens.iter().any(|t| {
            [
                "union",
                "intersect",
                "except",
                "with",
                "or",
                "not",
                "left",
                "right",
                "full",
            ]
            .iter()
            .any(|n| kw(t, n))
        })
    {
        return false;
    }
    let Some(from) = tokens.iter().position(|t| kw(t, "from")) else {
        return false;
    };
    if tokens.iter().filter(|t| kw(t, "from")).count() != 1 {
        return false;
    }
    let clause = |t: &Token| {
        [
            "where", "group", "order", "limit", "having", "offset", "fetch",
        ]
        .iter()
        .any(|n| kw(t, n))
    };
    let from_end = tokens
        .iter()
        .enumerate()
        .skip(from + 1)
        .find(|(_, t)| clause(t))
        .map_or(tokens.len(), |(i, _)| i);
    let Some(where_start) = tokens.iter().position(|t| kw(t, "where")) else {
        return false;
    };
    if tokens.iter().filter(|t| kw(t, "where")).count() != 1 {
        return false;
    }
    let where_end = tokens
        .iter()
        .enumerate()
        .skip(where_start + 1)
        .find(|(_, t)| clause(t))
        .map_or(tokens.len(), |(i, _)| i);
    type SourceReference = (String, String, Option<(usize, usize)>);
    let mut tables: Vec<SourceReference> = Vec::new();
    let mut i = from + 1;
    while i < from_end {
        let Some(mut table) = tokens.get(i).and_then(word) else {
            return false;
        };
        i += 1;
        while i + 1 < from_end && matches!(tokens[i], Token::Period) {
            let Some(part) = word(&tokens[i + 1]) else {
                return false;
            };
            table.push('.');
            table.push_str(&part);
            i += 2;
        }
        let mut alias = table.rsplit('.').next().unwrap_or("").to_string();
        if i < from_end && kw(&tokens[i], "as") {
            i += 1;
            let Some(a) = tokens.get(i).and_then(word) else {
                return false;
            };
            alias = a;
            i += 1;
        } else if i < from_end
            && !["join", "inner", "left", "right", "full", "cross", "on"]
                .iter()
                .any(|n| kw(&tokens[i], n))
            && !matches!(tokens[i], Token::Comma)
        {
            let Some(a) = word(&tokens[i]) else {
                return false;
            };
            alias = a;
            i += 1;
        }
        if tables.iter().any(|(_, a, _)| a == &alias) {
            return false;
        }
        tables.push((table, alias, None));
        if i >= from_end {
            break;
        }
        if kw(&tokens[i], "on") {
            i += 1;
            let start = i;
            let mut depth = 0i32;
            while i < from_end {
                match tokens[i] {
                    Token::LParen => depth += 1,
                    Token::RParen => {
                        depth -= 1;
                        if depth < 0 {
                            return false;
                        }
                    }
                    _ => {}
                }
                if depth == 0
                    && (matches!(tokens[i], Token::Comma)
                        || ["join", "inner", "left", "right", "full", "cross"]
                            .iter()
                            .any(|n| kw(&tokens[i], n)))
                {
                    break;
                }
                i += 1;
            }
            if depth != 0 {
                return false;
            }
            tables.last_mut().unwrap().2 = Some((start, i));
        }
        if i == from_end {
            break;
        }
        if matches!(tokens[i], Token::Comma) {
            i += 1;
        } else {
            if ["inner", "left", "right", "full", "cross"]
                .iter()
                .any(|n| kw(&tokens[i], n))
            {
                i += 1;
                if i < from_end && kw(&tokens[i], "outer") {
                    i += 1;
                }
            }
            if i >= from_end || !kw(&tokens[i], "join") {
                return false;
            }
            i += 1;
        }
    }
    if tables.is_empty() || (tables.len() > 1 && fields.is_empty()) {
        return false;
    }
    let param_len = |ts: &[Token]| -> usize {
        match ts {
            [Token::Colon | Token::AtSign, Token::Word(w), ..] if names.contains(&w.value) => 2,
            [Token::Placeholder(v), ..]
                if names
                    .iter()
                    .any(|n| v == &format!(":{n}") || v == &format!("@{n}")) =>
            {
                1
            }
            [Token::Word(w), ..]
                if w.quote_style.is_none() && names.iter().any(|n| w.value == format!("@{n}")) =>
            {
                1
            }
            _ => 0,
        }
    };
    let has_bound = |ts: &[Token], alias: &str, field: &str, qualified: bool| -> bool {
        let mut depth = 0i32;
        let mut start = 0;
        for end in 0..=ts.len() {
            if end < ts.len() {
                match ts[end] {
                    Token::LParen => depth += 1,
                    Token::RParen => depth -= 1,
                    _ => {}
                }
            }
            if depth < 0 {
                return false;
            }
            if end != ts.len() && !(depth == 0 && kw(&ts[end], "and")) {
                continue;
            }
            let part = &ts[start..end];
            start = end + 1;
            let field_len = |p: &[Token]| -> usize {
                if p.len() >= 3
                    && word(&p[0]).as_deref() == Some(alias)
                    && matches!(p[1], Token::Period)
                    && word(&p[2]).as_deref() == Some(field)
                {
                    3
                } else if !qualified && p.first().and_then(word).as_deref() == Some(field) {
                    1
                } else {
                    0
                }
            };
            let fl = field_len(part);
            if fl > 0
                && part
                    .get(fl)
                    .is_some_and(|t| matches!(t, Token::Eq | Token::Lt | Token::LtEq))
                && param_len(&part[fl + 1..]) > 0
                && fl + 1 + param_len(&part[fl + 1..]) == part.len()
            {
                return true;
            }
            let pl = param_len(part);
            if pl > 0
                && part
                    .get(pl)
                    .is_some_and(|t| matches!(t, Token::Eq | Token::Gt | Token::GtEq))
                && field_len(&part[pl + 1..]) > 0
                && pl + 1 + field_len(&part[pl + 1..]) == part.len()
            {
                return true;
            }
        }
        false
    };
    for (table, alias, on) in &tables {
        let Some(effective) = (if fields.is_empty() {
            Some(field)
        } else {
            fields.get(table).map(String::as_str)
        }) else {
            return false;
        };
        let qualified = tables.len() > 1;
        if !has_bound(
            &tokens[where_start + 1..where_end],
            alias,
            effective,
            qualified,
        ) && !on
            .is_some_and(|(start, end)| has_bound(&tokens[start..end], alias, effective, qualified))
        {
            return false;
        }
    }
    true
}

/// One section's result and provenance. The caller must supply the evidence ID
/// and snapshot of the same execution that produced `result`.
pub struct QueryDocumentSection<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub parameters: &'a BTreeMap<String, String>,
    pub result: &'a TypedResult,
    /// True only if the sealed manifest reports complete coverage.
    pub complete: bool,
    pub derivations: &'a [ComputedDerivation],
    pub evidence_id: &'a str,
    pub snapshot: &'a str,
    pub captured_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum QueryDocumentRenderError {
    #[error("invalid output path")]
    InvalidPath,
    #[error("a query document requires at least one section")]
    NoSections,
    #[error("a section has no evidence ID")]
    MissingEvidence,
    #[error("a truncated result cannot be rendered")]
    Truncated,
    #[error("a denied column is present in the result")]
    DeniedColumn,
    #[error("invalid result: {0}")]
    InvalidResult(String),
}

/// Rendered bytes are a function of the inputs; retry callers must retain the
/// first publication's captured times and evidence references.
#[derive(Debug, PartialEq, Eq)]
pub struct QueryDocument {
    pub path: String,
    pub body: String,
}

fn segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '|' => out.push_str("&#124;"),
            '\\' => out.push_str("&#92;"),
            '[' => out.push_str("&#91;"),
            ']' => out.push_str("&#93;"),
            '(' => out.push_str("&#40;"),
            ')' => out.push_str("&#41;"),
            '!' => out.push_str("&#33;"),
            '*' => out.push_str("&#42;"),
            '#' => out.push_str("&#35;"),
            '`' => out.push_str("&#96;"),
            '_' => out.push_str("&#95;"),
            '\n' | '\r' => out.push_str("<br>"),
            c if c.is_control() => out.push_str("&#xfffd;"),
            c => out.push(c),
        }
    }
    out
}

pub fn render_query_document(
    prefix: &str,
    name: &str,
    slice: chrono::NaiveDate,
    sections: &[QueryDocumentSection<'_>],
) -> Result<QueryDocument, QueryDocumentRenderError> {
    if prefix.len() > 900
        || !prefix.split('/').all(segment_ok)
        || prefix.split('/').next() == Some("evidence")
        || !segment_ok(name)
    {
        return Err(QueryDocumentRenderError::InvalidPath);
    }
    if sections.is_empty() {
        return Err(QueryDocumentRenderError::NoSections);
    }
    let path = format!("{prefix}/{name}/{slice}.md");
    if path.len() > 1024 {
        return Err(QueryDocumentRenderError::InvalidPath);
    }
    let mut body = format!(
        "# {}\n\nSlice: {slice}\n\nRender version: {QUERY_DOCUMENT_RENDER_VERSION}\n",
        escape(name)
    );
    for section in sections {
        let result = section.result;
        if section.evidence_id.trim().is_empty() {
            return Err(QueryDocumentRenderError::MissingEvidence);
        }
        if result.truncated || !section.complete {
            return Err(QueryDocumentRenderError::Truncated);
        }
        result
            .validate()
            .map_err(|e| QueryDocumentRenderError::InvalidResult(e.to_string()))?;
        if result.schema.columns.iter().any(|column| {
            result.denied_columns.iter().any(|denied| {
                denied.eq_ignore_ascii_case(&column.name) || denied.eq_ignore_ascii_case(&column.id)
            })
        }) {
            return Err(QueryDocumentRenderError::DeniedColumn);
        }
        write!(
            body,
            "\n## {}\n\n{}\n\n",
            escape(section.title),
            escape(section.description)
        )
        .unwrap();
        writeln!(body, "Captured at: {}  ", section.captured_at.to_rfc3339()).unwrap();
        writeln!(body, "Snapshot: {}  ", escape(section.snapshot)).unwrap();
        writeln!(body, "Evidence: {}  ", escape(section.evidence_id)).unwrap();
        writeln!(
            body,
            "Logical result hash: {}  ",
            crate::logical_result_hash(result)
        )
        .unwrap();
        writeln!(body, "Row count: {}  ", result.rows.len()).unwrap();
        body.push_str(
            "Completeness: complete\n\n### Parameters\n\n| Name | Value |\n| --- | --- |\n",
        );
        for (name, value) in section.parameters {
            writeln!(body, "| {} | {} |", escape(name), escape(value)).unwrap();
        }
        body.push_str("\n### Results\n\n");
        for column in &result.schema.columns {
            write!(
                body,
                "| {} ({}, {}) ",
                escape(&column.name),
                column.ty.as_str(),
                escape(column.unit.as_deref().unwrap_or("no unit"))
            )
            .unwrap();
        }
        body.push_str("|\n");
        for _ in &result.schema.columns {
            body.push_str("| --- ");
        }
        body.push_str("|\n");
        let mut rows: Vec<_> = result
            .rows
            .iter()
            .map(|row| {
                let values: Vec<_> = row.cells.iter().map(|cell| cell.canonical_text()).collect();
                let bytes: Vec<_> = row
                    .cells
                    .iter()
                    .map(|cell| cell.canonical_bytes())
                    .collect();
                (bytes, values)
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, values) in rows {
            for value in values {
                match value {
                    Some(value) => write!(body, "| {} ", escape(&value)).unwrap(),
                    None => body.push_str("| *NULL* "),
                }
            }
            body.push_str("|\n");
        }
        body.push_str(
            "\n### Derivations\n\n| Name | Operation | Value | Unit |\n| --- | --- | --- | --- |\n",
        );
        for d in section.derivations {
            writeln!(
                body,
                "| {} | {} | {} | {} |",
                escape(&d.reference),
                d.op.as_str(),
                escape(d.value.as_deref().unwrap_or("undefined")),
                escape(d.unit.as_deref().unwrap_or(""))
            )
            .unwrap();
        }
    }
    Ok(QueryDocument { path, body })
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_predicates_enforce_direction_for_all_placeholder_styles() {
        let names = vec!["as_of".to_string()];
        for (dialect, marker) in [
            ("postgres", "$1"),
            ("mysql", "$1"),
            ("sqlserver", "$1"),
            ("dynamodb-partiql", "?"),
            ("cosmos", "@as_of"),
        ] {
            for (operator, allowed) in [
                ("<=", true),
                ("<", true),
                ("=", true),
                (">=", false),
                (">", false),
            ] {
                let raw = format!("SELECT value FROM records WHERE effective_at {operator} :as_of");
                let compiled =
                    format!("SELECT value FROM records WHERE effective_at {operator} {marker}");
                assert_eq!(
                    super::history_field_compares_to_slice(&raw, "effective_at", &names),
                    allowed,
                    "{dialect} {raw}"
                );
                assert_eq!(
                    super::compiled_history_predicate(&compiled, "effective_at", &names, &names),
                    allowed,
                    "{dialect} {compiled}"
                );
            }
            for (operator, allowed) in [
                (">=", true),
                (">", true),
                ("=", true),
                ("<=", false),
                ("<", false),
            ] {
                let raw =
                    format!("SELECT value FROM records r WHERE :as_of {operator} r.effective_at");
                let compiled =
                    format!("SELECT value FROM records r WHERE {marker} {operator} r.effective_at");
                assert_eq!(
                    super::history_field_compares_to_slice(&raw, "effective_at", &names),
                    allowed,
                    "{dialect} {raw}"
                );
                assert_eq!(
                    super::compiled_history_predicate(&compiled, "effective_at", &names, &names),
                    allowed,
                    "{dialect} {compiled}"
                );
            }
            for suffix in [
                " OR value = 1",
                " UNION SELECT value FROM records WHERE value = 1",
                " AND value IN (SELECT value FROM records WHERE value = 1)",
            ] {
                let raw = format!("SELECT value FROM records WHERE effective_at <= :as_of{suffix}");
                assert!(
                    !super::history_field_compares_to_slice(&raw, "effective_at", &names),
                    "{dialect} {raw}"
                );
                let sql =
                    format!("SELECT value FROM records WHERE effective_at <= {marker}{suffix}");
                assert!(
                    !super::compiled_history_predicate(&sql, "effective_at", &names, &names),
                    "{dialect} {sql}"
                );
            }
        }
    }
    #[test]
    fn history_requires_a_bound_for_every_source_and_one_flat_scope() {
        let names = vec!["as_of".to_string()];
        let fields = BTreeMap::from([("t".into(), "e".into()), ("other".into(), "e".into())]);
        let good = [
            "SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= :as_of AND o.e <= :as_of",
            "SELECT t.v FROM t JOIN other o ON t.id = o.id AND o.e <= :as_of WHERE t.e <= :as_of",
            "SELECT t.v FROM t, other o WHERE t.e <= :as_of AND o.e <= :as_of",
        ];
        let bad = [
            "SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= :as_of",
            "SELECT (SELECT max(x) FROM other) FROM t WHERE e <= :as_of",
            "SELECT t.v FROM t, other o WHERE o.e <= :as_of",
            "SELECT v FROM t WHERE e <= :as_of AND x IN (SELECT x FROM other)",
            "WITH c AS (SELECT x FROM other) SELECT v FROM t WHERE e <= :as_of",
            "SELECT v FROM (SELECT x FROM other) t WHERE e <= :as_of",
            "SELECT v FROM t WHERE NOT e <= :as_of",
            "SELECT v FROM t WHERE e BETWEEN :as_of AND :as_of",
            "SELECT v FROM t WHERE CAST(e AS DATE) <= :as_of",
            "SELECT v FROM t WHERE max(e) <= :as_of",
            "SELECT v FROM t WHERE e <= '2020-01-01'",
            "SELECT v FROM t WHERE e <= :other",
            "SELECT v FROM t WHERE E <= :as_of",
            "SELECT v FROM t WHERE e <= :as_of OR x = 1",
            "SELECT t.v FROM t JOIN other o ON t.id=o.id WHERE t.e <= :as_of AND o.e >= :as_of",
            "SELECT t.v FROM t JOIN other o ON t.id=o.id WHERE t.e <= :as_of AND wrong.e <= :as_of",
            "SELECT t.v FROM t LEFT JOIN other o ON t.id=o.id AND o.e <= :as_of WHERE t.e <= :as_of",
        ];
        for sql in good {
            assert!(
                history_sources_compare_to_slice(sql, "e", &fields, &names),
                "{sql}"
            );
            assert!(
                compiled_history_sources_compare_to_slice(sql, "e", &fields, &names, &names),
                "{sql}"
            );
        }
        for sql in bad {
            assert!(
                !history_sources_compare_to_slice(sql, "e", &fields, &names),
                "{sql}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(sql, "e", &fields, &names, &names),
                "{sql}"
            );
        }
        assert!(!history_sources_compare_to_slice(
            good[0],
            "e",
            &BTreeMap::new(),
            &names
        ));
        for marker in ["$1", "?", "@as_of"] {
            let bounded = format!("SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= {marker} AND o.e <= {marker}");
            let unbounded =
                format!("SELECT t.v FROM t JOIN other o ON t.id = o.id WHERE t.e <= {marker}");
            let order = vec!["as_of".into(), "as_of".into()];
            assert!(
                compiled_history_sources_compare_to_slice(&bounded, "e", &fields, &names, &order),
                "{bounded}"
            );
            assert!(
                !compiled_history_sources_compare_to_slice(
                    &unbounded, "e", &fields, &names, &order
                ),
                "{unbounded}"
            );
        }
    }

    #[test]
    fn compiler_quoted_history_field_is_recognized() {
        assert!(super::compiled_history_predicate(
            "SELECT \"region\" FROM \"events\" WHERE \"effective_on\" <= ?",
            "effective_on",
            &["as_of".into()],
            &["as_of".into()],
        ));
        assert!(!super::compiled_history_predicate(
            "SELECT 'effective_on' FROM events WHERE region = ?",
            "effective_on",
            &["as_of".into()],
            &["as_of".into()],
        ));
        let names = ["as_of".into()];
        let order = ["other".into(), "as_of".into()];
        assert!(!super::compiled_history_predicate(
            "SELECT effective_on FROM events WHERE effective_on <= $1 AND other = $2",
            "effective_on",
            &names,
            &order,
        ));
        assert!(!super::compiled_history_predicate(
            "SELECT effective_on FROM events WHERE effective_on <= ? AND other = ?",
            "effective_on",
            &names,
            &order,
        ));
    }
    use super::*;
    use crate::{AuthorizationClass, Column, ColumnType, ResultSchema, Row, RowIdRule, Value};

    fn result() -> TypedResult {
        TypedResult {
            schema: ResultSchema {
                columns: vec![
                    Column::new("id", "id", ColumnType::Int64).key(),
                    Column::new("amount", "amount", ColumnType::Int64).unit("USD"),
                ],
                row_id_rule: RowIdRule::Keys,
                order_by: vec![],
            },
            rows: vec![
                Row::new(vec![Value::Int64(2), Value::Int64(20)]),
                Row::new(vec![Value::Int64(1), Value::Int64(10)]),
            ],
            truncated: false,
            denied_columns: vec!["secret".into()],
            authorization_class: AuthorizationClass::default(),
        }
    }

    fn section<'a>(
        result: &'a TypedResult,
        params: &'a BTreeMap<String, String>,
        evidence: &'a str,
    ) -> QueryDocumentSection<'a> {
        QueryDocumentSection {
            title: "Pipeline",
            description: "Open | opportunities",
            parameters: params,
            result,
            complete: true,
            derivations: &[],
            evidence_id: evidence,
            snapshot: "position-1",
            captured_at: chrono::DateTime::parse_from_rfc3339("2026-10-31T12:00:00Z")
                .unwrap()
                .to_utc(),
        }
    }

    #[test]
    fn escapes_markdown_distinguishes_null_and_sorts_position_rows() {
        assert_eq!(
            escape("[]()!*#`_<>|\\"),
            "&#91;&#93;&#40;&#41;&#33;&#42;&#35;&#96;&#95;&lt;&gt;&#124;&#92;"
        );
        let mut data = TypedResult {
            schema: ResultSchema {
                columns: vec![Column::new("text", "text", ColumnType::String).nullable()],
                row_id_rule: RowIdRule::Position,
                order_by: vec!["text".into()],
            },
            rows: vec![
                Row::new(vec![Value::String("z".into())]),
                Row::new(vec![Value::String("[]()!*#`_<>|\\".into())]),
                Row::new(vec![Value::Null]),
                Row::new(vec![Value::String("".into())]),
            ],
            truncated: false,
            denied_columns: vec![],
            authorization_class: AuthorizationClass::default(),
        };
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        let params = BTreeMap::new();
        let render = |data: &TypedResult| {
            render_query_document("reports", "sample", date, &[section(data, &params, "ev")])
                .unwrap()
                .body
        };
        let first = render(&data);
        assert!(first.contains("| *NULL* |"));
        assert!(first.contains("|  |"));
        assert!(first.contains("&#91;&#93;&#40;&#41;&#33;&#42;&#35;&#96;&#95;&lt;&gt;&#124;&#92;"));
        data.rows.reverse();
        let second = render(&data);
        let table = |body: &str| {
            body.split("### Results\n\n")
                .nth(1)
                .unwrap()
                .split("\n### Derivations")
                .next()
                .unwrap()
                .to_string()
        };
        assert_eq!(table(&first), table(&second));
        assert!(first.contains("Render version: query-documents@2"));
    }

    #[test]
    fn renders_distinct_slices_and_two_separately_cited_sections() {
        let data = result();
        let params = BTreeMap::from([("as_of".into(), "2026-10-31".into())]);
        let sections = [
            section(&data, &params, "ev-one"),
            section(&data, &params, "ev-two"),
        ];
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        let a = render_query_document("reports/pipeline", "monthly", date, &sections).unwrap();
        assert_eq!(
            a,
            render_query_document("reports/pipeline", "monthly", date, &sections).unwrap()
        );
        assert_eq!(a.path, "reports/pipeline/monthly/2026-10-31.md");
        assert_ne!(
            a.path,
            render_query_document(
                "reports/pipeline",
                "monthly",
                date.succ_opt().unwrap(),
                &sections
            )
            .unwrap()
            .path
        );
        assert!(a.body.contains("Evidence: ev-one") && a.body.contains("Evidence: ev-two"));
        assert!(a.body.contains("amount (int64, USD)"));
        assert!(a.body.contains("Open &#124; opportunities"));
        assert!(!a.body.contains("secret"));
        let mut reversed = data.clone();
        reversed.rows.reverse();
        let other = [
            section(&reversed, &params, "ev-one"),
            section(&reversed, &params, "ev-two"),
        ];
        assert_eq!(
            a,
            render_query_document("reports/pipeline", "monthly", date, &other).unwrap()
        );
    }

    #[test]
    fn refuses_unsafe_or_incomplete_input() {
        let mut data = result();
        let params = BTreeMap::new();
        let date = chrono::NaiveDate::from_ymd_opt(2026, 10, 31).unwrap();
        assert_eq!(
            render_query_document(
                "../reports",
                "monthly",
                date,
                &[section(&data, &params, "ev")]
            ),
            Err(QueryDocumentRenderError::InvalidPath)
        );
        assert_eq!(
            render_query_document(
                "evidence",
                "monthly",
                date,
                &[section(&data, &params, "ev")]
            ),
            Err(QueryDocumentRenderError::InvalidPath)
        );
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "")]),
            Err(QueryDocumentRenderError::MissingEvidence)
        );
        data.truncated = true;
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "ev")]),
            Err(QueryDocumentRenderError::Truncated)
        );
        data.truncated = false;
        let mut incomplete = section(&data, &params, "ev");
        incomplete.complete = false;
        assert_eq!(
            render_query_document("reports", "monthly", date, &[incomplete]),
            Err(QueryDocumentRenderError::Truncated)
        );
        data.denied_columns.push("AMOUNT".into());
        assert_eq!(
            render_query_document("reports", "monthly", date, &[section(&data, &params, "ev")]),
            Err(QueryDocumentRenderError::DeniedColumn)
        );
    }
}
