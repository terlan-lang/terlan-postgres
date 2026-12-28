//! Resolve plain PostgreSQL conflict targets from the migration catalog.
//! Absent catalogs and unsupported index definitions require a live check.
use super::{
    direct_column, postgres_identifier_name, SchemaConstraint, SchemaRelation,
    SqlDatabaseValidationError,
};
use sqlparser::ast::{ConflictTarget, Expr, OnConflict, OnConflictAction, Statement};
use sqlparser::{dialect::PostgreSqlDialect, parser::Parser};
use std::collections::BTreeSet;

impl SchemaConstraint {
    /// pg_get_constraintdef emits the timing clause after the key definition.
    fn deferrable(&self) -> bool {
        let timing = self
            .definition
            .rsplit_once(')')
            .map_or("", |(_, tail)| tail);
        timing.trim_start().starts_with("DEFERRABLE")
    }
}

pub(super) fn validate(
    conflict: &OnConflict,
    relation: &SchemaRelation,
) -> Result<(), SqlDatabaseValidationError> {
    let invalid = |reason| SqlDatabaseValidationError::InvalidConflictTarget {
        relation: format!("{}.{}", relation.schema, relation.name),
        reason,
    };
    let update = matches!(conflict.action, OnConflictAction::DoUpdate(_));
    match &conflict.conflict_target {
        None if update => Err(invalid("requires a conflict target for DO UPDATE".into())),
        None => Ok(()),
        Some(ConflictTarget::OnConstraint(name)) => {
            let Some(constraints) = &relation.constraints else {
                return Ok(());
            };
            let Some(id) = name.0.first().and_then(|part| part.as_ident()) else {
                return Ok(());
            };
            let key = postgres_identifier_name(id);
            let Some(constraint) = constraints.iter().find(|c| c.name == key) else {
                return Err(invalid(format!("references unknown constraint `{key}`")));
            };
            match constraint.kind.as_str() {
                "p" | "u" => {}
                "x" if !update => {}
                _ => {
                    return Err(invalid(format!(
                        "cannot use constraint `{key}` for this action"
                    )))
                }
            }
            if constraint.deferrable() {
                return Err(invalid(format!("cannot use deferrable constraint `{key}`")));
            }
            Ok(())
        }
        Some(ConflictTarget::Columns(keys)) => {
            for key in keys {
                direct_column(&Expr::Identifier(key.clone()), relation, None)?;
            }
            let columns = keys
                .iter()
                .map(postgres_identifier_name)
                .collect::<BTreeSet<_>>();
            if supports_key(relation, &columns) == Some(false) {
                let names = columns.into_iter().collect::<Vec<_>>().join(", ");
                return Err(invalid(format!(
                    "has no matching unique index for ({names})"
                )));
            }
            Ok(())
        }
    }
}

/// A plain target must cover every key column in any order. INCLUDE columns
/// carry data only. Never infer absence from an incomplete catalog or parse.
fn supports_key(relation: &SchemaRelation, keys: &BTreeSet<String>) -> Option<bool> {
    for index in relation.indexes.as_ref()? {
        let statements = Parser::parse_sql(&PostgreSqlDialect {}, &index.definition).ok()?;
        let [Statement::CreateIndex(create)] = statements.as_slice() else {
            return None;
        };
        if !create.unique {
            continue;
        }
        let columns = create
            .columns
            .iter()
            .map(|column| match &column.column.expr {
                Expr::Identifier(id) => Some(postgres_identifier_name(id)),
                _ => None,
            })
            .collect::<Option<BTreeSet<_>>>()?;
        if columns != *keys {
            continue;
        }
        if create.predicate.is_some() {
            // Predicate implication belongs to the PostgreSQL planner.
            return None;
        }
        if relation.constraints.iter().flatten().any(|constraint| {
            constraint.name == index.name
                && constraint.deferrable()
                && matches!(constraint.kind.as_str(), "p" | "u")
        }) {
            continue;
        }
        return Some(true);
    }
    Some(false)
}
