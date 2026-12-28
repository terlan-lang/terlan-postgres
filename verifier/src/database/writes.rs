//! Check write targets and describe RETURNING using the same snapshot as reads.
use super::{bindings, ParameterType, SchemaColumn};
use super::{
    direct_column, expressions, physical_table, postgres_identifier_name, projection_fields,
    resolve_relation, DatabaseSchemaSnapshot, SchemaRelation, SqlDatabaseProjectionColumn,
    SqlDatabaseValidationError,
};
use expressions::Scope;
use sqlparser::ast::{
    Assignment, AssignmentTarget, Expr, FromTable, ObjectName, OnConflictAction, OnInsert,
    Statement, TableObject,
};

/// A composite assignment can have a field path after the stored column.
pub(super) fn target<'a>(
    name: &ObjectName,
    relation: &'a SchemaRelation,
) -> Result<Option<&'a SchemaColumn>, SqlDatabaseValidationError> {
    if let Some(column) = name.0.first().and_then(|part| part.as_ident()) {
        let stored = direct_column(&Expr::Identifier(column.clone()), relation, None)?;
        if name.0.len() == 1 {
            return Ok(stored);
        }
    }
    Ok(None)
}

/// UPDATE and ON CONFLICT share target validation. Only the latter binds EXCLUDED.
fn check_assignments(
    assignments: &[Assignment],
    relation: &SchemaRelation,
    alias: Option<&str>,
    scope: Scope,
    parameters: &[ParameterType],
) -> Result<(), SqlDatabaseValidationError> {
    for assignment in assignments {
        match &assignment.target {
            AssignmentTarget::ColumnName(name) => {
                if let Some(column) = target(name, relation)? {
                    bindings::check(column, &assignment.value, parameters)?;
                }
            }
            AssignmentTarget::Tuple(names) => {
                for name in names {
                    target(name, relation)?;
                }
            }
        }
        if !matches!(&assignment.value, Expr::Identifier(id) if id.quote_style.is_none() && id.value.eq_ignore_ascii_case("default"))
        {
            expressions::write_reference(&assignment.value, relation, alias, scope, parameters)?;
        }
    }
    Ok(())
}

pub(super) fn describe(
    statement: &Statement,
    snapshot: &DatabaseSchemaSnapshot,
    parameters: &[ParameterType],
) -> Result<Option<Vec<SqlDatabaseProjectionColumn>>, SqlDatabaseValidationError> {
    let (name, alias, returning, selection) = match statement {
        Statement::Insert(insert) => {
            let TableObject::TableName(name) = &insert.table else {
                return Ok(None);
            };
            let alias = insert
                .table_alias
                .as_ref()
                .map(|a| postgres_identifier_name(&a.alias));
            (name, alias, insert.returning.as_deref(), None)
        }
        Statement::Update(update) if update.from.is_none() => {
            let Some((name, alias)) = physical_table(&update.table) else {
                return Ok(None);
            };
            (
                name,
                alias,
                update.returning.as_deref(),
                update.selection.as_ref(),
            )
        }
        Statement::Delete(delete) if delete.using.is_none() => {
            let FromTable::WithFromKeyword(tables) = &delete.from else {
                return Ok(None);
            };
            let [table] = tables.as_slice() else {
                return Ok(None);
            };
            let Some((name, alias)) = physical_table(table) else {
                return Ok(None);
            };
            (
                name,
                alias,
                delete.returning.as_deref(),
                delete.selection.as_ref(),
            )
        }
        _ => return Ok(None),
    };
    let Some(relation) = resolve_relation(name, snapshot)? else {
        return Ok(None);
    };
    let alias = alias.as_deref();
    match statement {
        Statement::Insert(insert) => {
            bindings::values(insert, relation, parameters)?;
            if let Some(OnInsert::OnConflict(conflict)) = &insert.on {
                super::conflicts::validate(conflict, relation)?;
                if let OnConflictAction::DoUpdate(action) = &conflict.action {
                    check_assignments(
                        &action.assignments,
                        relation,
                        alias,
                        Scope::Conflict,
                        parameters,
                    )?;
                    if let Some(predicate) = &action.selection {
                        expressions::boolean_guard(predicate, parameters)?;
                        expressions::write_reference(
                            predicate,
                            relation,
                            alias,
                            Scope::Conflict,
                            parameters,
                        )?;
                    }
                }
            }
        }
        Statement::Update(update) => {
            check_assignments(
                &update.assignments,
                relation,
                alias,
                Scope::Table,
                parameters,
            )?;
        }
        _ => {}
    }
    if let Some(predicate) = selection {
        expressions::boolean_guard(predicate, parameters)?;
        expressions::write_reference(predicate, relation, alias, Scope::Table, parameters)?;
    }
    let Some(items) = returning else {
        return Ok(None);
    };
    if !expressions::returning(items, relation, alias, parameters)? {
        return Ok(None);
    }
    projection_fields(
        &snapshot.metadata,
        items,
        None,
        super::Sources::One(relation),
        alias,
    )
}
