//! Resolve comma-separated groups of joined sources. Only the local
//! copies of the columns on a null-extended side change their nullability.
use super::{
    direct_column, expressions, postgres_identifier_name as ident, projection_fields,
    validate_qualifier, ParameterType, SchemaColumn, SchemaRelation, SqlDatabaseProjectionColumn,
    SqlDatabaseValidationError as Error,
};
use sqlparser::ast::{
    Expr, JoinConstraint, JoinOperator, ObjectName, OrderBy, Select, TableFactor,
};
use std::collections::HashSet;

pub(super) struct Table {
    pub(super) relation: SchemaRelation,
    pub(super) alias: Option<String>,
}

impl Table {
    fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.relation.name)
    }

    fn extend_nulls(&mut self) {
        for column in &mut self.relation.columns {
            column.nullable = true;
        }
    }
}

/// The preceding inputs available to a correlated subquery, nearest first.
pub(super) type Outer<'a> = Option<&'a Sources<'a>>;

#[derive(Clone, Copy)]
pub(super) enum Sources<'a> {
    One(&'a SchemaRelation),
    Joined(&'a [Table], &'a [SchemaColumn], Outer<'a>),
}

impl<'a> Sources<'a> {
    pub(super) fn has_column(self, name: &str) -> bool {
        match self {
            Self::One(table) => table.columns.iter().any(|c| c.name == name),
            Self::Joined(_, output, outer) => {
                output.iter().any(|c| c.name == name)
                    || outer.is_some_and(|parent| parent.has_column(name))
            }
        }
    }

    pub(super) fn whole_row(self, name: &str, alias: Option<&str>) -> bool {
        match self {
            Self::One(table) => alias.unwrap_or(&table.name) == name,
            Self::Joined(tables, _, outer) => {
                tables.iter().any(|t| t.name() == name)
                    || outer.is_some_and(|parent| parent.whole_row(name, None))
            }
        }
    }

    pub(super) fn qualified(
        self,
        name: &ObjectName,
        alias: Option<&str>,
    ) -> Result<&'a SchemaRelation, Error> {
        match self {
            Self::One(table) => {
                validate_qualifier(name, table, alias)?;
                Ok(table)
            }
            Self::Joined(tables, _, outer) => tables
                .iter()
                .find(|t| validate_qualifier(name, &t.relation, t.alias.as_deref()).is_ok())
                .map(|t| Ok(&t.relation))
                .unwrap_or_else(|| match outer {
                    Some(parent) => parent.qualified(name, None),
                    None => Err(Error::UnknownQualifier(name.to_string())),
                }),
        }
    }
}

pub(super) fn resolve_column<'a>(
    expr: &Expr,
    sources: Sources<'a>,
    alias: Option<&str>,
) -> Result<Option<&'a SchemaColumn>, Error> {
    let (tables, output, outer) = match sources {
        Sources::One(table) => return direct_column(expr, table, alias),
        Sources::Joined(tables, output, outer) => (tables, output, outer),
    };
    match expr {
        Expr::CompoundIdentifier(parts) if parts.len() == 2 => {
            let name = ident(&parts[0]);
            let Some(table) = tables.iter().find(|t| t.name() == name) else {
                return match outer {
                    Some(parent) => resolve_column(expr, *parent, None),
                    None => Err(Error::UnknownQualifier(name)),
                };
            };
            direct_column(expr, &table.relation, table.alias.as_deref())
        }
        Expr::CompoundIdentifier(parts) if parts.len() == 3 => {
            let schema = ident(&parts[0]);
            let name = ident(&parts[1]);
            let Some(table) = tables.iter().find(|t| {
                t.alias.is_none() && t.relation.schema == schema && t.relation.name == name
            }) else {
                return match outer {
                    Some(parent) => resolve_column(expr, *parent, None),
                    None => Err(Error::UnknownQualifier(format!("{schema}.{name}"))),
                };
            };
            direct_column(&Expr::Identifier(parts[2].clone()), &table.relation, None)
        }
        Expr::Identifier(id) => {
            let name = ident(id);
            let mut columns = output.iter().filter(|column| column.name == name);
            match (columns.next(), columns.next()) {
                (Some(column), None) => Ok(Some(column)),
                (Some(_), Some(_)) => Err(Error::AmbiguousColumn(name)),
                _ if tables.iter().any(|t| t.name() == name) => Ok(None),
                _ => match outer {
                    Some(parent) => resolve_column(expr, *parent, None),
                    None => Err(Error::UnknownColumn {
                        relation: tables
                            .iter()
                            .map(Table::name)
                            .collect::<Vec<_>>()
                            .join(", "),
                        column: name,
                    }),
                },
            }
        }
        _ => Ok(None),
    }
}

fn key<'a>(columns: &'a [SchemaColumn], name: &str, side: &str) -> Result<&'a SchemaColumn, Error> {
    let mut found = columns.iter().filter(|c| c.name == name);
    let first = found.next().ok_or_else(|| {
        Error::InvalidUsing(format!("column `{name}` is missing from the {side} input"))
    })?;
    if found.next().is_some() {
        return Err(Error::AmbiguousColumn(name.into()));
    }
    Ok(first)
}

// PostgreSQL chooses a common output type even when only one side is preserved.
// Leave other implicit conversions and domain rules to the live catalog.
pub(super) fn common_type<'a>(
    a: &'a SchemaColumn,
    b: &'a SchemaColumn,
) -> Option<&'a SchemaColumn> {
    if a.user_type_schema != "pg_catalog" || b.user_type_schema != "pg_catalog" {
        return None;
    }
    if a.user_type_name == b.user_type_name {
        return Some(a);
    }
    // The string casts work both ways, so PostgreSQL keeps the first
    // candidate. The remaining families have one-way implicit promotions.
    let string =
        |c: &SchemaColumn| matches!(c.user_type_name.as_str(), "text" | "varchar" | "bpchar");
    if string(a) && string(b) {
        return Some(a);
    }
    for family in [
        &["int2", "int4", "int8", "numeric", "float4", "float8"][..],
        &["date", "timestamp", "timestamptz"],
        &["time", "timetz"],
    ] {
        let rank = |c: &SchemaColumn| family.iter().position(|name| *name == c.user_type_name);
        if let Some(left) = rank(a) {
            return Some(if left > rank(b)? { a } else { b });
        }
    }
    None
}

// Keep the merged row separate from the qualified input columns. A FULL
// join can have a required merged key even though both qualified keys are optional.
fn merge(
    names: &[String],
    left: &mut Vec<SchemaColumn>,
    start: usize,
    right: &[SchemaColumn],
    null_left: bool,
    null_right: bool,
) -> Result<bool, Error> {
    let mut seen = HashSet::new();
    let mut output = Vec::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            return Err(Error::InvalidUsing(format!(
                "column `{name}` occurs more than once"
            )));
        }
        let a = key(&left[start..], name, "left")?;
        let b = key(right, name, "right")?;
        let Some(common) = common_type(a, b) else {
            return Ok(false);
        };
        let mut column = common.clone();
        column.nullable = (null_right && a.nullable) || (null_left && b.nullable);
        output.push(column);
    }
    for column in left.drain(start..) {
        if !seen.contains(column.name.as_str()) {
            output.push(SchemaColumn {
                nullable: column.nullable || null_left,
                ..column
            });
        }
    }
    for column in right {
        if !seen.contains(column.name.as_str()) {
            output.push(SchemaColumn {
                nullable: column.nullable || null_right,
                ..column.clone()
            });
        }
    }
    left.extend(output);
    Ok(true)
}

// LATERAL sees preceding comma groups and eligible left inputs at one
// namespace level. Duplicate names must remain ambiguous across groups.
fn source(
    scope: &mut super::queries::Scope<'_>,
    factor: &TableFactor,
    tables: &[Table],
    visible: Sources<'_>,
    outer: Outer<'_>,
) -> Result<Option<Table>, Error> {
    let parents = if matches!(factor, TableFactor::Derived { lateral: true, .. }) {
        Some(&visible)
    } else {
        outer
    };
    let Some(next) = scope.table(factor, parents)? else {
        return Ok(None);
    };
    if let Some(previous) = tables
        .iter()
        .find(|t| !t.name().is_empty() && t.name() == next.name())
    {
        // Same physical name in distinct schemas can be legal when fully qualified.
        if previous.alias.is_none()
            && next.alias.is_none()
            && previous.relation.schema != next.relation.schema
        {
            return Ok(None);
        }
        return Err(Error::DuplicateQualifier(next.name().into()));
    }
    Ok(Some(next))
}

pub(super) fn project(
    select: &Select,
    order: Option<&OrderBy>,
    scope: &mut super::queries::Scope<'_>,
    parameters: &[ParameterType],
    outer: Outer<'_>,
) -> Result<Option<Vec<SqlDatabaseProjectionColumn>>, Error> {
    use JoinOperator::*;
    let mut output = Vec::new();
    let mut tables = Vec::new();
    for from in &select.from {
        // Explicit joins bind more tightly than commas. Their conditions,
        // merged keys and null extension operate only inside the current group.
        let start = tables.len();
        let offset = output.len();
        let preceding = Sources::Joined(&tables, &output, outer);
        let Some(first) = source(scope, &from.relation, &tables, preceding, outer)? else {
            return Ok(None);
        };
        if select.from.len() == 1 && from.joins.is_empty() && outer.is_none() {
            let source = Sources::One(&first.relation);
            let alias = first.alias.as_deref();
            expressions::validate(select, order, source, alias, parameters)?;
            return projection_fields(
                &scope.snapshot.metadata,
                &select.projection,
                Some(select),
                source,
                alias,
            );
        }
        output.extend_from_slice(&first.relation.columns);
        tables.push(first);
        for join in &from.joins {
            let (constraint, left, right) = match &join.join_operator {
                Join(c) | Inner(c) | CrossJoin(c) => (c, false, false),
                Left(c) | LeftOuter(c) => (c, false, true),
                Right(c) | RightOuter(c) => (c, true, false),
                FullOuter(c) => (c, true, true),
                _ => return Ok(None),
            };
            let visible = if left {
                Sources::Joined(&tables[..start], &output[..offset], outer)
            } else {
                Sources::Joined(&tables, &output, outer)
            };
            let Some(next) = source(scope, &join.relation, &tables, visible, outer)? else {
                return Ok(None);
            };
            let index = tables.len();
            tables.push(next);
            // ON sees the current pair, before extending either side and before
            // any tables from subsequent joins are in scope.
            let incoming = &tables[index].relation.columns;
            match constraint {
                JoinConstraint::On(expr) => {
                    output.extend_from_slice(incoming);
                    expressions::boolean_guard(expr, parameters)?;
                    expressions::check_reference(
                        expr,
                        Sources::Joined(&tables[start..], &output[offset..], outer),
                        None,
                        expressions::Scope::Table,
                        parameters,
                    )?;
                    let split = output.len() - incoming.len();
                    for (i, column) in output.iter_mut().enumerate().skip(offset) {
                        column.nullable |= if i < split { left } else { right };
                    }
                }
                JoinConstraint::Using(keys) => {
                    let mut names = Vec::new();
                    for key in keys {
                        let [part] = key.0.as_slice() else {
                            return Ok(None);
                        };
                        let Some(id) = part.as_ident() else {
                            return Ok(None);
                        };
                        names.push(ident(id));
                    }
                    if !merge(&names, &mut output, offset, incoming, left, right)? {
                        return Ok(None);
                    }
                }
                JoinConstraint::Natural => {
                    let names: Vec<_> = output[offset..]
                        .iter()
                        .filter(|a| incoming.iter().any(|b| a.name == b.name))
                        .map(|column| column.name.clone())
                        .collect();
                    if !merge(&names, &mut output, offset, incoming, left, right)? {
                        return Ok(None);
                    }
                }
                JoinConstraint::None if matches!(join.join_operator, CrossJoin(_)) => {
                    output.extend_from_slice(incoming);
                }
                _ => return Ok(None),
            }
            if left {
                for table in &mut tables[start..index] {
                    table.extend_nulls();
                }
            }
            if right {
                tables[index].extend_nulls();
            }
        }
    }
    let sources = Sources::Joined(&tables, &output, outer);
    expressions::validate(select, order, sources, None, parameters)?;
    projection_fields(
        &scope.snapshot.metadata,
        &select.projection,
        Some(select),
        sources,
        None,
    )
}
