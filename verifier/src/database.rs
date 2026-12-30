use std::collections::HashSet;

use sqlparser::ast::{
    Expr, Ident, ObjectName, Select, SelectItem, SelectItemQualifiedWildcardKind, Statement,
    TableFactor, TableWithJoins,
};

use crate::analysis::ParameterType;
use serde::{Deserialize, Serialize};

mod bindings;
mod casts;
mod conflicts;
mod expressions;
mod joins;
mod queries;
use joins::Sources;
mod writes;

#[cfg(test)]
#[path = "database_test.rs"]
mod tests;

#[derive(Deserialize)]
pub(crate) struct DatabaseSchemaSnapshot {
    #[serde(rename = "providerMetadata", default)]
    metadata: casts::Metadata,
    #[serde(default)]
    enums: Vec<SchemaEnum>,
    relations: Vec<SchemaRelation>,
}

#[derive(Deserialize)]
struct SchemaEnum {
    schema: String,
    name: String,
}

#[derive(Deserialize)]
struct SchemaRelation {
    schema: String,
    name: String,
    columns: Vec<SchemaColumn>,
    constraints: Option<Vec<SchemaConstraint>>,
    indexes: Option<Vec<SchemaIndex>>,
}

#[derive(Deserialize)]
struct SchemaConstraint {
    name: String,
    kind: String,
    definition: String,
}

#[derive(Deserialize)]
struct SchemaIndex {
    name: String,
    definition: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SchemaColumn {
    name: String,
    ordinal: i64,
    data_type: String,
    user_type_schema: String,
    user_type_name: String,
    nullable: bool,
    default: Option<String>,
    identity: bool,
    identity_generation: Option<String>,
    generated: bool,
    generation_expression: Option<String>,
}

/// One database-resolved output column in projection order.
#[derive(Debug, Clone, Eq, PartialEq, Serialize)]
pub(crate) struct SqlDatabaseProjectionColumn {
    pub(crate) output_name: String,
    pub(crate) source_column: SchemaColumn,
}

/// Stable database-authoritative SQL validation failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SqlDatabaseValidationError {
    UnknownRelation(String),
    UnknownColumn { relation: String, column: String },
    UnknownQualifier(String),
    AmbiguousColumn(String),
    DuplicateQualifier(String),
    InvalidUsing(String),
    InvalidSource(String),
    InvalidBinding(String),
    InvalidConflictTarget { relation: String, reason: String },
    DuplicateOutputName(String),
}

impl SqlDatabaseValidationError {
    pub(crate) fn message(&self) -> String {
        match self {
            Self::InvalidConflictTarget { relation, reason } => {
                format!("SQL ON CONFLICT on relation `{relation}` {reason}")
            }
            Self::UnknownRelation(relation) => {
                format!("SQL query references unknown relation `{relation}`")
            }
            Self::UnknownColumn { relation, column } => {
                format!("SQL query references unknown column `{column}` on relation `{relation}`")
            }
            Self::InvalidBinding(message) => message.clone(),
            Self::AmbiguousColumn(column) => {
                format!("SQL column reference `{column}` is ambiguous")
            }
            Self::DuplicateQualifier(name) => {
                format!("SQL relation qualifier `{name}` occurs more than once")
            }
            Self::InvalidSource(reason) => format!("SQL {reason}"),
            Self::InvalidUsing(reason) => format!("SQL JOIN USING {reason}"),
            Self::UnknownQualifier(qualifier) => {
                format!("SQL query references unknown relation qualifier `{qualifier}`")
            }
            Self::DuplicateOutputName(name) => {
                format!("SQL projection contains duplicate output name `{name}`")
            }
        }
    }
}

/// Describe the outer result using the application snapshot and local query scopes.
pub(crate) fn statement_schema_projection(
    statement: &Statement,
    snapshot: &DatabaseSchemaSnapshot,
    parameters: &[ParameterType],
) -> Result<Option<Vec<SqlDatabaseProjectionColumn>>, SqlDatabaseValidationError> {
    match statement {
        Statement::Query(query) => queries::describe(query, snapshot, parameters),
        _ => writes::describe(statement, snapshot, parameters),
    }
}

fn physical_table(from: &TableWithJoins) -> Option<(&ObjectName, Option<String>)> {
    if !from.joins.is_empty() {
        return None;
    }
    physical_factor(&from.relation)
}

fn physical_factor(factor: &TableFactor) -> Option<(&ObjectName, Option<String>)> {
    let TableFactor::Table {
        name, alias, args, ..
    } = factor
    else {
        return None;
    };
    if args.is_some()
        || alias
            .as_ref()
            .is_some_and(|table| !table.columns.is_empty())
    {
        return None;
    }
    Some((
        name,
        alias
            .as_ref()
            .map(|alias| postgres_identifier_name(&alias.name)),
    ))
}

fn resolve_relation<'a>(
    name: &ObjectName,
    snapshot: &'a DatabaseSchemaSnapshot,
) -> Result<Option<&'a SchemaRelation>, SqlDatabaseValidationError> {
    let Some((schema, relation_name)) = relation_identity(name) else {
        return Ok(None);
    };
    let relation = snapshot
        .relations
        .iter()
        .find(|r| r.schema == schema && r.name == relation_name)
        .ok_or_else(|| {
            SqlDatabaseValidationError::UnknownRelation(format!("{schema}.{relation_name}"))
        })?;
    Ok(Some(relation))
}

fn projection_fields(
    snapshot: &DatabaseSchemaSnapshot,
    items: &[SelectItem],
    select: Option<&Select>,
    relation: Sources<'_>,
    alias: Option<&str>,
) -> Result<Option<Vec<SqlDatabaseProjectionColumn>>, SqlDatabaseValidationError> {
    let mut fields = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        match item {
            SelectItem::ExprWithAliases { .. } => return Ok(None),
            SelectItem::Wildcard(_) => match relation {
                Sources::One(table) => append_wildcard(table, &mut fields, &mut seen)?,
                Sources::Joined(_, output, _) => {
                    for column in output {
                        append_output(column.name.clone(), column, &mut fields, &mut seen)?;
                    }
                }
            },
            SelectItem::QualifiedWildcard(qualifier, _) => {
                let SelectItemQualifiedWildcardKind::ObjectName(qualifier) = qualifier else {
                    return Ok(None);
                };
                let relation = relation.qualified(qualifier, alias)?;
                append_wildcard(relation, &mut fields, &mut seen)?;
            }
            SelectItem::UnnamedExpr(expression) => {
                if let Some(column) = casts::describe(expression, relation, alias, snapshot)? {
                    append_output(column.name.clone(), &column, &mut fields, &mut seen)?;
                    continue;
                }
                let Some(column) = joins::resolve_column(expression, relation, alias)? else {
                    return Ok(None);
                };
                append_output(column.name.clone(), column, &mut fields, &mut seen)?;
            }
            SelectItem::ExprWithAlias {
                expr,
                alias: output,
            } => {
                let name = postgres_identifier_name(output);
                if let Some(column) = casts::describe(expr, relation, alias, snapshot)? {
                    append_output(name, &column, &mut fields, &mut seen)?;
                    continue;
                }
                let computed;
                let column = if let Some(column) = joins::resolve_column(expr, relation, alias)? {
                    column
                } else if let Some(result) =
                    expressions::computed(expr, select, relation, alias, &name, fields.len() + 1)
                {
                    computed = result;
                    &computed
                } else {
                    return Ok(None);
                };
                append_output(name, column, &mut fields, &mut seen)?;
            }
        }
    }
    Ok((!fields.is_empty()).then_some(fields))
}

fn direct_column<'a>(
    expression: &Expr,
    relation: &'a SchemaRelation,
    alias: Option<&str>,
) -> Result<Option<&'a SchemaColumn>, SqlDatabaseValidationError> {
    let column = match expression {
        Expr::Identifier(column) => postgres_identifier_name(column),
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            let qualifier = postgres_identifier_name(&parts[0]);
            validate_qualifier_name(&qualifier, relation, alias)?;
            postgres_identifier_name(&parts[1])
        }
        Expr::CompoundIdentifier(_) => return Ok(None),
        _ => return Ok(None),
    };
    relation
        .columns
        .iter()
        .find(|item| item.name == column)
        .map(Some)
        .ok_or_else(|| SqlDatabaseValidationError::UnknownColumn {
            relation: if relation.schema.is_empty() {
                relation.name.clone()
            } else {
                format!("{}.{}", relation.schema, relation.name)
            },
            column,
        })
}

fn append_wildcard(
    relation: &SchemaRelation,
    fields: &mut Vec<SqlDatabaseProjectionColumn>,
    seen: &mut HashSet<String>,
) -> Result<(), SqlDatabaseValidationError> {
    let mut columns = relation.columns.iter().collect::<Vec<_>>();
    columns.sort_by_key(|column| column.ordinal);
    for column in columns {
        append_output(column.name.clone(), column, fields, seen)?;
    }
    Ok(())
}

fn append_output(
    output: String,
    source_column: &SchemaColumn,
    fields: &mut Vec<SqlDatabaseProjectionColumn>,
    seen: &mut HashSet<String>,
) -> Result<(), SqlDatabaseValidationError> {
    if !seen.insert(output.clone()) {
        return Err(SqlDatabaseValidationError::DuplicateOutputName(output));
    }
    fields.push(SqlDatabaseProjectionColumn {
        output_name: output,
        source_column: source_column.clone(),
    });
    Ok(())
}

fn relation_identity(name: &ObjectName) -> Option<(String, String)> {
    let parts = name
        .0
        .iter()
        .map(|part| part.as_ident().map(postgres_identifier_name))
        .collect::<Option<Vec<_>>>()?;
    match parts.as_slice() {
        [relation] => Some(("public".to_string(), relation.clone())),
        [schema, relation] => Some((schema.clone(), relation.clone())),
        _ => None,
    }
}

fn validate_qualifier(
    qualifier: &ObjectName,
    relation: &SchemaRelation,
    alias: Option<&str>,
) -> Result<(), SqlDatabaseValidationError> {
    let parts = qualifier
        .0
        .iter()
        .map(|part| part.as_ident().map(postgres_identifier_name))
        .collect::<Option<Vec<_>>>();
    let Some(parts) = parts else {
        return Err(SqlDatabaseValidationError::UnknownQualifier(
            qualifier.to_string(),
        ));
    };
    let qualifier = parts.join(".");
    let valid = match alias {
        Some(alias) => qualifier == alias,
        None => {
            qualifier == relation.name
                || qualifier == format!("{}.{}", relation.schema, relation.name)
        }
    };
    if valid {
        Ok(())
    } else {
        Err(SqlDatabaseValidationError::UnknownQualifier(qualifier))
    }
}

fn validate_qualifier_name(
    qualifier: &str,
    relation: &SchemaRelation,
    alias: Option<&str>,
) -> Result<(), SqlDatabaseValidationError> {
    if qualifier == alias.unwrap_or(&relation.name) {
        Ok(())
    } else {
        Err(SqlDatabaseValidationError::UnknownQualifier(
            qualifier.to_string(),
        ))
    }
}

fn postgres_identifier_name(identifier: &Ident) -> String {
    if identifier.quote_style.is_some() {
        identifier.value.clone()
    } else {
        identifier.value.to_ascii_lowercase()
    }
}
