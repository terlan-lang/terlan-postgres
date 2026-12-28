//! Check direct bindings where both the parameter and target type are known.
use super::{ParameterType, SchemaColumn, SchemaRelation, SqlDatabaseValidationError};
use sqlparser::ast::{Expr, Insert, SetExpr, Value};

/// A cast or expression has its own output type. Only parentheses are transparent.
pub(super) fn check(
    column: &SchemaColumn,
    mut value: &Expr,
    parameters: &[ParameterType],
) -> Result<(), SqlDatabaseValidationError> {
    while let Expr::Nested(inner) = value {
        value = inner;
    }
    let Expr::Value(value) = value else {
        return Ok(());
    };
    let Value::Placeholder(slot) = &value.value else {
        return Ok(());
    };
    if column.user_type_schema != "pg_catalog" {
        return Ok(());
    }
    check_slot(slot, &column.user_type_name, parameters, || {
        format!("column `{}` ({})", column.name, column.data_type)
    })
}

/// Direct comparisons and conditional results share one Terlan scalar contract.
pub(super) fn check_slot(
    slot: &str,
    kind: &str,
    parameters: &[ParameterType],
    context: impl FnOnce() -> String,
) -> Result<(), SqlDatabaseValidationError> {
    let expected = match kind {
        "int2" | "int4" | "int8" | "oid" => ParameterType::Int,
        "bool" => ParameterType::Bool,
        "bpchar" | "char" | "name" | "text" | "varchar" => ParameterType::Binary,
        _ => return Ok(()),
    };
    // checked_statement has already validated each one-based parameter position.
    let actual = slot
        .strip_prefix('$')
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
        .and_then(|index| parameters.get(index))
        .ok_or_else(|| {
            SqlDatabaseValidationError::InvalidBinding(format!("SQL parameter {slot} is missing"))
        })?;
    if *actual != expected {
        return Err(SqlDatabaseValidationError::InvalidBinding(format!(
            "SQL parameter {slot} has type {actual:?} for {}, expected {expected:?}",
            context()
        )));
    }
    Ok(())
}

/// Resolve each VALUES row in target order, independent of placeholder numbering.
pub(super) fn values(
    insert: &Insert,
    relation: &SchemaRelation,
    parameters: &[ParameterType],
) -> Result<(), SqlDatabaseValidationError> {
    let mut columns = Vec::new();
    if insert.columns.is_empty() {
        columns.extend(relation.columns.iter().map(Some));
        columns.sort_by_key(|column| column.map(|c| c.ordinal));
    } else {
        for name in &insert.columns {
            columns.push(super::writes::target(name, relation)?);
        }
    }
    let Some(source) = &insert.source else {
        return Ok(());
    };
    let SetExpr::Values(values) = source.body.as_ref() else {
        return Ok(());
    };
    // With no column list PostgreSQL permits a prefix of the table columns.
    // Every later row must still supply the same number of expressions.
    let width = if insert.columns.is_empty() {
        values
            .rows
            .first()
            .map_or(0, |row| row.content.len())
            .min(columns.len())
    } else {
        columns.len()
    };
    for (index, row) in values.rows.iter().enumerate() {
        let count = row.content.len();
        if count != width {
            return Err(SqlDatabaseValidationError::InvalidBinding(format!(
                "SQL VALUES row {} has width {count} for {} target columns",
                index + 1,
                width
            )));
        }
        for (column, value) in columns.iter().zip(&row.content) {
            if let Some(column) = column {
                check(column, value, parameters)?;
            }
        }
    }
    Ok(())
}
