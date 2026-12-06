// SPDX-License-Identifier: Apache-2.0
//! Strict compiler for the supported Cosmos NoSQL query subset.

use super::{check_column, refuse, CompileScope, CompiledStatement, Result};
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, SelectItem,
    SetExpr, Statement, TableFactor, UnaryOperator, Value,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;

/// Compile a single-container query against the declared source properties.
pub fn compile(sql: &str, scope: &CompileScope) -> Result<CompiledStatement> {
    if scope.tables.len() != 1 {
        return Err(refuse(
            "Cosmos contracts must declare exactly one container",
        ));
    }
    let (sql, order) = parameters(sql, &scope.parameters)?;
    let statements = Parser::parse_sql(&GenericDialect {}, &sql)
        .map_err(|e| refuse(format!("Cosmos statement did not parse: {e}")))?;
    let [Statement::Query(query)] = statements.as_slice() else {
        return Err(refuse("Cosmos contracts require exactly one SELECT"));
    };
    if query.with.is_some()
        || query.limit.is_some()
        || !query.limit_by.is_empty()
        || query.offset.is_some()
        || query.fetch.is_some()
        || !query.locks.is_empty()
        || query.for_clause.is_some()
        || query.settings.is_some()
        || query.format_clause.is_some()
    {
        return Err(refuse("unsupported Cosmos query clause"));
    }
    let SetExpr::Select(select) = query.body.as_ref() else {
        return Err(refuse("Cosmos contracts require SELECT"));
    };
    if select.distinct.is_some()
        || select.top.is_some()
        || select.into.is_some()
        || select.from.len() != 1
        || !select.lateral_views.is_empty()
        || select.prewhere.is_some()
        || !select.cluster_by.is_empty()
        || !select.distribute_by.is_empty()
        || !select.sort_by.is_empty()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || select.qualify.is_some()
        || select.value_table_mode.is_some()
        || select.connect_by.is_some()
    {
        return Err(refuse("unsupported Cosmos SELECT clause"));
    }
    let from = &select.from[0];
    if !from.joins.is_empty() {
        return Err(refuse("Cosmos JOIN is not supported"));
    }
    let TableFactor::Table {
        name,
        alias,
        args,
        with_hints,
        version,
        with_ordinality,
        partitions,
    } = &from.relation
    else {
        return Err(refuse("Cosmos requires one container"));
    };
    if name.0.len() != 1
        || name.0[0].quote_style.is_some()
        || args.is_some()
        || !with_hints.is_empty()
        || version.is_some()
        || *with_ordinality
        || !partitions.is_empty()
    {
        return Err(refuse("unsupported Cosmos container reference"));
    }
    let table = &name.0[0].value;
    if !scope.tables.contains(&table.to_lowercase()) {
        return Err(refuse("Cosmos container was not declared"));
    }
    let binding = match alias {
        Some(alias) if alias.name.quote_style.is_none() && alias.columns.is_empty() => {
            &alias.name.value
        }
        Some(_) => return Err(refuse("unsupported Cosmos container alias")),
        None => table,
    };
    for item in &select.projection {
        match item {
            SelectItem::UnnamedExpr(e) => expression(e, binding, scope)?,
            SelectItem::ExprWithAlias { expr, alias } if alias.quote_style.is_none() => {
                expression(expr, binding, scope)?
            }
            _ => return Err(refuse("Cosmos projections must name declared properties")),
        }
    }
    if let Some(e) = &select.selection {
        expression(e, binding, scope)?;
    }
    match &select.group_by {
        GroupByExpr::Expressions(exprs, modifiers) if modifiers.is_empty() => {
            for e in exprs {
                expression(e, binding, scope)?;
            }
        }
        _ => return Err(refuse("unsupported Cosmos GROUP BY")),
    }
    if let Some(order_by) = &query.order_by {
        if order_by.interpolate.is_some() {
            return Err(refuse("unsupported Cosmos ORDER BY modifier"));
        }
        for item in &order_by.exprs {
            if item.nulls_first.is_some() || item.with_fill.is_some() {
                return Err(refuse("unsupported Cosmos ORDER BY modifier"));
            }
            expression(&item.expr, binding, scope)?;
        }
    }
    let canonical = statements[0].to_string();
    // Only the compiler introduces positional placeholders; the lexer below
    // rejects caller-supplied '$' and '@' outside string literals.
    let text = cosmos_parameters(&sql, &order);
    Ok(CompiledStatement {
        sql: text,
        parameter_order: order,
        plan_hash: crate::canon::hash_hex(canonical.as_bytes()),
    })
}

fn cosmos_parameters(sql: &str, order: &[String]) -> String {
    let mut out = String::new();
    let mut chars = sql.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\'' {
            out.push(c);
            if quoted && chars.peek() == Some(&'\'') {
                out.push(chars.next().unwrap());
            } else {
                quoted = !quoted;
            }
        } else if c == '$' && !quoted {
            let mut digits = String::new();
            while chars.peek().is_some_and(char::is_ascii_digit) {
                digits.push(chars.next().unwrap());
            }
            let index: usize = digits.parse().expect("compiler generated placeholder");
            out.push('@');
            out.push_str(&order[index - 1]);
        } else {
            out.push(c);
        }
    }
    out
}

fn expression(expr: &Expr, binding: &str, scope: &CompileScope) -> Result<()> {
    match expr {
        Expr::CompoundIdentifier(parts)
            if parts.len() == 2
                && parts.iter().all(|p| p.quote_style.is_none())
                && parts[0].value == binding =>
        {
            check_column(&parts[1].value, scope)
        }
        Expr::Value(Value::Placeholder(_))
        | Expr::Value(Value::Number(_, _))
        | Expr::Value(Value::SingleQuotedString(_))
        | Expr::Value(Value::Boolean(_))
        | Expr::Value(Value::Null) => Ok(()),
        Expr::BinaryOp {
            left,
            op:
                BinaryOperator::Plus
                | BinaryOperator::Minus
                | BinaryOperator::Multiply
                | BinaryOperator::Divide
                | BinaryOperator::Modulo
                | BinaryOperator::Eq
                | BinaryOperator::NotEq
                | BinaryOperator::Gt
                | BinaryOperator::GtEq
                | BinaryOperator::Lt
                | BinaryOperator::LtEq
                | BinaryOperator::And
                | BinaryOperator::Or,
            right,
        } => {
            expression(left, binding, scope)?;
            expression(right, binding, scope)
        }
        Expr::Nested(e)
        | Expr::UnaryOp {
            op: UnaryOperator::Not | UnaryOperator::Plus | UnaryOperator::Minus,
            expr: e,
        } => expression(e, binding, scope),
        Expr::Function(f)
            if f.name.0.len() == 1
                && f.name.0[0].quote_style.is_none()
                && ["sum", "count", "min", "max", "avg"]
                    .contains(&f.name.0[0].value.to_lowercase().as_str())
                && matches!(f.parameters, FunctionArguments::None)
                && f.filter.is_none()
                && f.null_treatment.is_none()
                && f.over.is_none()
                && f.within_group.is_empty() =>
        {
            let FunctionArguments::List(args) = &f.args else {
                return Err(refuse("unsupported Cosmos aggregate arguments"));
            };
            if args.duplicate_treatment.is_some()
                || !args.clauses.is_empty()
                || args.args.len() != 1
            {
                return Err(refuse("unsupported Cosmos aggregate arguments"));
            }
            match &args.args[0] {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => expression(e, binding, scope),
                _ => Err(refuse("unsupported Cosmos aggregate argument")),
            }
        }
        _ => Err(refuse("unsupported Cosmos expression")),
    }
}

fn parameters(sql: &str, declared: &[String]) -> Result<(String, Vec<String>)> {
    let mut out = String::new();
    let mut order = Vec::new();
    let mut chars = sql.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            return Err(refuse(
                "backslash escapes are not permitted in Cosmos statements",
            ));
        }
        if c == '\'' {
            out.push(c);
            if quoted && chars.peek() == Some(&'\'') {
                out.push(chars.next().unwrap());
            } else {
                quoted = !quoted;
            }
        } else if !quoted && matches!(c, '$' | '@' | '"' | '`' | '[' | ']') {
            return Err(refuse("unsupported Cosmos placeholder or identifier"));
        } else if !quoted
            && ((c == '-' && chars.peek() == Some(&'-'))
                || (c == '/' && chars.peek() == Some(&'*')))
        {
            return Err(refuse("comments are not permitted in Cosmos statements"));
        } else if !quoted && c == ':' {
            let mut name = String::new();
            while chars
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                name.push(chars.next().unwrap());
            }
            if name.is_empty() || !declared.contains(&name) {
                return Err(refuse("undeclared Cosmos parameter"));
            }
            let index = match order.iter().position(|n| n == &name) {
                Some(i) => i,
                None => {
                    order.push(name);
                    order.len() - 1
                }
            };
            out.push_str(&format!("${}", index + 1));
        } else {
            out.push(c);
        }
    }
    if quoted {
        return Err(refuse("unterminated Cosmos string"));
    }
    Ok((out, order))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> CompileScope {
        CompileScope::new(
            &["orders".into()],
            &["region".into(), "amount".into(), "created".into()],
            &["as_of".into()],
        )
        .deny(&["secret".into()])
    }

    #[test]
    fn accepts_a_parameterized_grouped_query() {
        let sql = "SELECT c.region, SUM(c.amount) AS total FROM orders c WHERE c.created <= :as_of GROUP BY c.region ORDER BY c.region";
        let compiled = compile(sql, &scope()).unwrap();
        assert!(compiled.sql.contains("@as_of"));
        assert_eq!(compiled.parameter_order, ["as_of"]);
    }

    #[test]
    fn refuses_undeclared_denied_and_unsupported_constructs() {
        for sql in [
            "SELECT * FROM orders c",
            "SELECT c.secret FROM orders c",
            "SELECT c.region FROM orders c WHERE c.secret = 1",
            "SELECT c.region FROM orders c ORDER BY c.secret",
            "SELECT c.extra FROM orders c",
            "SELECT c.region FROM other c",
            "SELECT udf.foo(c.region) FROM orders c",
            "DELETE FROM orders",
            "SELECT c.region FROM orders c WHERE c.created = :unknown",
            "SELECT c.region FROM orders c WHERE c.created = $1",
            "SELECT c.region FROM orders c WHERE c.region = 'x\\' OR c.secret = 1",
            "SELECT c.region FROM orders c JOIN other d ON c.region = d.region",
            "SELECT c.region FROM orders c; DELETE FROM orders",
        ] {
            assert!(compile(sql, &scope()).is_err(), "{sql}");
        }
    }

    #[test]
    fn placeholders_inside_strings_stay_literal() {
        let compiled = compile(
            "SELECT c.region FROM orders c WHERE c.region = '$1:as_of' AND c.created <= :as_of",
            &scope(),
        )
        .unwrap();
        assert!(compiled.sql.contains("'$1:as_of'"));
        assert!(compiled.sql.contains("@as_of"));
    }

    #[test]
    fn refuses_contracts_with_multiple_declared_containers() {
        let mut scope = scope();
        scope.tables.insert("other".into());
        assert!(compile("SELECT c.region FROM orders c", &scope).is_err());
    }
}
