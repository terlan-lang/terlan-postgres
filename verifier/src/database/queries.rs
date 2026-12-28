//! Query-local result descriptors. Ordinary CTEs are visible after definition.
//! An unresolved name still shadows a physical table of the same name.
mod recursive;
use super::{
    joins::{self, Outer, Table},
    physical_factor, postgres_identifier_name as ident, resolve_relation, writes,
    DatabaseSchemaSnapshot, ParameterType, SchemaColumn, SchemaRelation,
    SqlDatabaseProjectionColumn as Field, SqlDatabaseValidationError as Error,
};
use sqlparser::ast::{
    Expr, OrderBy, OrderByKind, Query, SetExpr, SetOperator, SetQuantifier, TableAlias,
    TableFactor, Value,
};
use std::collections::HashSet;

type Projection = Result<Option<Vec<Field>>, Error>;

pub(super) struct Scope<'a> {
    pub(super) snapshot: &'a DatabaseSchemaSnapshot,
    parameters: &'a [ParameterType],
    bindings: Vec<(String, Option<Vec<SchemaColumn>>)>,
}

pub(super) fn describe(
    query: &Query,
    snapshot: &DatabaseSchemaSnapshot,
    parameters: &[ParameterType],
) -> Projection {
    Scope {
        snapshot,
        parameters,
        bindings: Vec::new(),
    }
    .query(query, None)
}

impl Scope<'_> {
    fn query(&mut self, query: &Query, outer: Outer<'_>) -> Projection {
        let start = self.bindings.len();
        let result = self
            .bind_with(query, outer)
            .and_then(|()| self.expression(&query.body, query.order_by.as_ref(), outer));
        self.bindings.truncate(start);
        result
    }

    fn bind_with(&mut self, query: &Query, outer: Outer<'_>) -> Result<(), Error> {
        if let Some(with) = &query.with {
            let mut names = HashSet::new();
            for cte in &with.cte_tables {
                let name = ident(&cte.alias.name);
                if !names.insert(name.clone()) {
                    return Err(Error::InvalidSource(format!(
                        "CTE `{name}` occurs more than once"
                    )));
                }
            }
            if with.recursive {
                self.recursive_bindings(&with.cte_tables, &names, outer)?;
            } else {
                for cte in &with.cte_tables {
                    self.bind(cte, outer)?;
                }
            }
        }
        Ok(())
    }

    fn bind(&mut self, cte: &sqlparser::ast::Cte, outer: Outer<'_>) -> Result<(), Error> {
        let fields = self
            .query(&cte.query, outer)?
            .map(columns)
            .map(|fields| rename(fields, &cte.alias))
            .transpose()?;
        self.bindings.push((ident(&cte.alias.name), fields));
        Ok(())
    }

    fn expression(
        &mut self,
        body: &SetExpr,
        order: Option<&OrderBy>,
        outer: Outer<'_>,
    ) -> Projection {
        match body {
            SetExpr::Select(select) => {
                if select.from.is_empty() && outer.is_some() {
                    let sources = joins::Sources::Joined(&[], &[], outer);
                    super::expressions::validate(select, order, sources, None, self.parameters)?;
                    return super::projection_fields(
                        &self.snapshot.metadata,
                        &select.projection,
                        Some(select),
                        sources,
                        None,
                    );
                }
                if select.from.is_empty() {
                    return Ok(None);
                }
                joins::project(select, order, self, self.parameters, outer)
            }
            SetExpr::Query(inner) => self.query(inner, outer),
            SetExpr::SetOperation {
                left,
                op,
                right,
                set_quantifier: SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None,
            } if *op != SetOperator::Minus => {
                let a = self.expression(left, None, outer)?;
                let b = self.expression(right, None, outer)?;
                match (a, b) {
                    (Some(a), Some(b)) => combine(*op, a, b, order),
                    _ => Ok(None),
                }
            }
            SetExpr::Insert(write) | SetExpr::Update(write) | SetExpr::Delete(write) => {
                writes::describe(write, self.snapshot, self.parameters)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn table(
        &mut self,
        factor: &TableFactor,
        outer: Outer<'_>,
    ) -> Result<Option<Table>, Error> {
        if let TableFactor::Derived {
            subquery,
            alias,
            sample: None,
            lateral,
        } = factor
        {
            // A lateral source with no visible left side still has a known
            // (empty) namespace, even when its SELECT has no FROM clause.
            let empty = joins::Sources::Joined(&[], &[], None);
            let outer = outer.or_else(|| lateral.then_some(&empty));
            let Some(fields) = self.query(subquery, outer)? else {
                return Ok(None);
            };
            let mut columns = columns(fields);
            let name = if let Some(alias) = alias {
                columns = rename(columns, alias)?;
                ident(&alias.name)
            } else {
                String::new()
            };
            return Ok(Some(local(name, columns, None)));
        }
        let Some((name, alias)) = physical_factor(factor) else {
            return Ok(None);
        };
        if let [part] = name.0.as_slice() {
            if let Some(id) = part.as_ident() {
                let key = ident(id);
                if let Some((_, fields)) = self.bindings.iter().rev().find(|(n, _)| *n == key) {
                    return Ok(fields.clone().map(|columns| local(key, columns, alias)));
                }
            }
        }
        let Some(source) = resolve_relation(name, self.snapshot)? else {
            return Ok(None);
        };
        let mut columns = source.columns.clone();
        columns.sort_by_key(|column| column.ordinal);
        let mut table = local(source.name.clone(), columns, alias);
        table.relation.schema.clone_from(&source.schema);
        Ok(Some(table))
    }
}

fn local(name: String, columns: Vec<SchemaColumn>, alias: Option<String>) -> Table {
    Table {
        alias,
        relation: SchemaRelation {
            schema: String::new(),
            name,
            columns,
            indexes: None,
            constraints: None,
        },
    }
}

// Ordinals and names belong to the SELECT list. A projected value no longer
// carries the physical column's identity or write default.
fn columns(fields: Vec<Field>) -> Vec<SchemaColumn> {
    fields
        .into_iter()
        .enumerate()
        .map(|(index, field)| projected(field.output_name, index, field.source_column))
        .collect()
}

fn projected(name: String, index: usize, source: SchemaColumn) -> SchemaColumn {
    SchemaColumn {
        name,
        ordinal: index as i64 + 1,
        default: None,
        identity: false,
        identity_generation: None,
        generated: false,
        generation_expression: None,
        ..source
    }
}

fn rename(mut fields: Vec<SchemaColumn>, alias: &TableAlias) -> Result<Vec<SchemaColumn>, Error> {
    if alias.columns.len() > fields.len() {
        return Err(Error::InvalidSource(format!(
            "source `{}` has {} columns but {} aliases",
            ident(&alias.name),
            fields.len(),
            alias.columns.len()
        )));
    }
    for (field, label) in fields.iter_mut().zip(&alias.columns) {
        field.name = ident(&label.name);
    }
    let mut names = HashSet::new();
    for field in &fields {
        if !names.insert(&field.name) {
            return Err(Error::AmbiguousColumn(field.name.clone()));
        }
    }
    Ok(fields)
}

// PostgreSQL pairs fields by position and takes labels from the first input.
// Resolve each node separately so parentheses and operator precedence matter.
fn combine(
    op: SetOperator,
    mut left: Vec<Field>,
    right: Vec<Field>,
    order: Option<&OrderBy>,
) -> Projection {
    if left.len() != right.len() {
        return Err(Error::InvalidSource(format!(
            "{op} requires equal column counts (left {}, right {})",
            left.len(),
            right.len()
        )));
    }
    if let Some(OrderByKind::Expressions(keys)) = order.map(|o| &o.kind) {
        for key in keys {
            match &key.expr {
                Expr::Identifier(id) => {
                    let name = ident(id);
                    if !left.iter().any(|f| f.output_name == name) {
                        return Err(Error::InvalidSource(format!(
                            "{op} ORDER BY references unknown output `{name}`"
                        )));
                    }
                }
                Expr::Value(value) => {
                    if let Value::Number(n, _) = &value.value {
                        if let Ok(index) = n.parse::<usize>() {
                            if index == 0 || index > left.len() {
                                return Err(Error::InvalidSource(format!(
                                    "{op} ORDER BY position {index} is outside the result"
                                )));
                            }
                        }
                    }
                }
                _ => {
                    return Err(Error::InvalidSource(format!(
                        "{op} ORDER BY requires an output name or position"
                    )))
                }
            }
        }
    }
    let mut resolved = true;
    for (index, (field, other)) in left.iter_mut().zip(right).enumerate() {
        let a = &field.source_column;
        let b = &other.source_column;
        let Some(common) = joins::common_type(a, b) else {
            // Only reject known incompatible categories. Catalog-defined
            // casts and other promotions require PostgreSQL's type catalog.
            let category = |c: &SchemaColumn| match c.user_type_name.as_str() {
                "int2" | "int4" | "int8" | "numeric" | "float4" | "float8" => Some("numeric"),
                "text" | "varchar" | "bpchar" => Some("string"),
                "bool" => Some("boolean"),
                _ => None,
            };
            if a.user_type_schema == "pg_catalog" && b.user_type_schema == "pg_catalog" {
                if let (Some(x), Some(y)) = (category(a), category(b)) {
                    if x != y {
                        return Err(Error::InvalidSource(format!(
                            "{op} column {} has incompatible types {} and {}",
                            index + 1,
                            a.data_type,
                            b.data_type
                        )));
                    }
                }
            }
            resolved = false;
            continue;
        };
        let nullable = match op {
            SetOperator::Union => a.nullable || b.nullable,
            SetOperator::Intersect => a.nullable && b.nullable,
            SetOperator::Except => a.nullable,
            SetOperator::Minus => unreachable!(),
        };
        field.source_column = projected(field.output_name.clone(), index, common.clone());
        field.source_column.nullable = nullable;
    }
    Ok(resolved.then_some(left))
}
