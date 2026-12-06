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
    use sqlparser::dialect::GenericDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};

    let Ok(tokens) = Tokenizer::new(&GenericDialect {}, statement).tokenize() else {
        return false;
    };
    let mut question_index = 0;
    let mut normalized = Vec::new();
    for token in tokens {
        match &token {
            Token::Placeholder(value) if value == "?" => {
                let Some(name) = parameter_order.get(question_index) else {
                    return false;
                };
                question_index += 1;
                normalized.push(format!(":{name}"));
            }
            Token::Placeholder(value) if value.starts_with('$') => {
                let Some(index) = value[1..]
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                else {
                    return false;
                };
                let Some(name) = parameter_order.get(index) else {
                    return false;
                };
                normalized.push(format!(":{name}"));
            }
            _ => normalized.push(token.to_string()),
        }
    }
    history_predicate(&normalized.join(" "), field, names, true)
}

/// Conservatively recognize a direct effective-time comparison in a reviewed
/// statement. The ordinary dialect compiler must still accept the statement
/// before it can execute. Strings and comments never count as identifiers.
pub fn history_field_compares_to_slice(statement: &str, field: &str, names: &[String]) -> bool {
    history_predicate(statement, field, names, false)
}

fn history_predicate(statement: &str, field: &str, names: &[String], compiled: bool) -> bool {
    use sqlparser::dialect::GenericDialect;
    use sqlparser::tokenizer::{Token, Tokenizer};

    let Ok(tokens) = Tokenizer::new(&GenericDialect {}, statement).tokenize() else {
        return false;
    };
    let tokens: Vec<_> = tokens
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    let is_word = |token: &Token, name: &str| matches!(token, Token::Word(word) if (compiled || word.quote_style.is_none()) && word.value == name);
    let keyword = |token: &Token, name: &str| matches!(token, Token::Word(word) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(name));
    if tokens
        .iter()
        .filter(|token| keyword(token, "where"))
        .count()
        != 1
        || tokens.iter().any(|token| {
            ["union", "intersect", "except"]
                .iter()
                .any(|name| keyword(token, name))
        })
    {
        return false;
    }
    let Some(start) = tokens.iter().position(|token| keyword(token, "where")) else {
        return false;
    };
    let tail = &tokens[start + 1..];
    let end = tail
        .iter()
        .position(|token| {
            ["group", "order", "limit", "having"]
                .iter()
                .any(|name| keyword(token, name))
        })
        .unwrap_or(tail.len());
    let filter = &tail[..end];
    if filter
        .iter()
        .any(|token| keyword(token, "or") || keyword(token, "not"))
    {
        return false;
    }
    let parameter_len = |tokens: &[Token]| -> usize {
        match tokens {
            [Token::Colon | Token::AtSign, Token::Word(word), ..]
                if names.iter().any(|name| name == &word.value) =>
            {
                2
            }
            [Token::Placeholder(value), ..]
                if names
                    .iter()
                    .any(|name| value == &format!(":{name}") || value == &format!("@{name}")) =>
            {
                1
            }
            [Token::Word(word), ..]
                if word.quote_style.is_none()
                    && names.iter().any(|name| word.value == format!("@{name}")) =>
            {
                1
            }
            _ => 0,
        }
    };
    let field_first = |token: &Token| matches!(token, Token::Eq | Token::Lt | Token::LtEq);
    let parameter_first = |token: &Token| matches!(token, Token::Eq | Token::Gt | Token::GtEq);
    let starts_conjunct = |start: usize| {
        let mut depth = 0_i32;
        for token in &filter[..start] {
            match token {
                Token::LParen => depth += 1,
                Token::RParen => depth -= 1,
                _ => {}
            }
            if depth < 0 {
                return false;
            }
        }
        depth == 0 && (start == 0 || keyword(&filter[start - 1], "and"))
    };
    let ends_conjunct = |end: usize| end == filter.len() || keyword(&filter[end], "and");
    for (index, token) in filter.iter().enumerate() {
        let field_start = if index >= 2
            && matches!(filter[index - 1], Token::Period)
            && matches!(filter[index - 2], Token::Word(_))
        {
            index - 2
        } else {
            index
        };
        let len = if index + 2 <= filter.len() {
            parameter_len(&filter[index + 2..])
        } else {
            0
        };
        if is_word(token, field)
            && (index == 0 || !matches!(filter[index - 1], Token::Colon | Token::AtSign))
            && filter.get(index + 1).is_some_and(field_first)
            && len > 0
            && starts_conjunct(field_start)
            && ends_conjunct(index + 2 + len)
        {
            return true;
        }
        let len = parameter_len(&filter[index..]);
        let field_index = index + len + 1;
        let field_len = if filter
            .get(field_index)
            .is_some_and(|token| is_word(token, field))
        {
            1
        } else if matches!(filter.get(field_index), Some(Token::Word(_)))
            && matches!(filter.get(field_index + 1), Some(Token::Period))
            && filter
                .get(field_index + 2)
                .is_some_and(|token| is_word(token, field))
        {
            3
        } else {
            0
        };
        if len > 0
            && filter.get(index + len).is_some_and(parameter_first)
            && field_len > 0
            && starts_conjunct(index)
            && ends_conjunct(field_index + field_len)
        {
            return true;
        }
    }
    false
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
                    format!("SELECT value FROM records WHERE :as_of {operator} r.effective_at");
                let compiled =
                    format!("SELECT value FROM records WHERE {marker} {operator} r.effective_at");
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
