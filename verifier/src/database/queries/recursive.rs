//! Resolve dependencies before checking a recursive UNION. Its seed supplies
//! the working table's types. Only nullability can grow during iteration.
use super::*;
use sqlparser::ast::{Cte, Ident, JoinOperator, SelectItem, Visit, Visitor};
use std::{collections::VecDeque, ops::ControlFlow};

#[derive(Default)]
struct Namespace {
    visible: HashSet<String>,
    pending: VecDeque<String>,
}

#[derive(Default)]
struct References {
    names: Vec<String>,
    scopes: Vec<Namespace>,
}

impl Visitor for References {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        let mut scope = Namespace::default();
        if let Some(with) = &query.with {
            let names = with.cte_tables.iter().map(|cte| ident(&cte.alias.name));
            if with.recursive {
                scope.visible.extend(names);
            } else {
                scope.pending.extend(names);
            }
        }
        self.scopes.push(scope);
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<()> {
        self.scopes.pop();
        // sqlparser visits the WITH definitions as the first direct child
        // queries, in order. An ordinary CTE can read the outer binding of
        // its own name, then hides it from the next definition and the body.
        if let Some(parent) = self.scopes.last_mut() {
            if let Some(name) = parent.pending.pop_front() {
                parent.visible.insert(name);
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<()> {
        if let TableFactor::Table {
            name, args: None, ..
        } = factor
        {
            if let [part] = name.0.as_slice() {
                if let Some(id) = part.as_ident() {
                    let key = ident(id);
                    if !self
                        .scopes
                        .iter()
                        .rev()
                        .any(|scope| scope.visible.contains(&key))
                    {
                        self.names.push(key);
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }
}

fn references(node: &impl Visit) -> References {
    let mut refs = References::default();
    let _ = node.visit(&mut refs);
    refs
}

// An outer join may preserve the working table, but it cannot supply
// null-extended rows in place of the recursive reference.
fn check_join_side(step: &SetExpr, name: &str) -> Result<(), Error> {
    let SetExpr::Select(select) = step else {
        return Ok(());
    };
    let contains = |factor: &TableFactor| references(factor).names.iter().any(|n| n == name);
    for from in &select.from {
        let mut previous = contains(&from.relation);
        for join in &from.joins {
            use JoinOperator::*;
            let current = contains(&join.relation);
            let nullable = match &join.join_operator {
                Left(_) | LeftOuter(_) => current,
                Right(_) | RightOuter(_) => previous,
                FullOuter(_) => previous || current,
                _ => false,
            };
            if nullable {
                return Err(Error::InvalidSource(format!(
                    "recursive CTE `{name}` occurs on the nullable side of an outer join"
                )));
            }
            previous |= current;
        }
    }
    Ok(())
}

impl Scope<'_> {
    pub(super) fn recursive_bindings(
        &mut self,
        ctes: &[Cte],
        names: &HashSet<String>,
        outer: Outer<'_>,
    ) -> Result<(), Error> {
        let mut pending = Vec::new();
        for cte in ctes {
            let name = ident(&cte.alias.name);
            let refs = references(cte.query.as_ref());
            let count = refs.names.iter().filter(|n| **n == name).count();
            let deps: Vec<_> = refs
                .names
                .into_iter()
                .filter(|n| *n != name && names.contains(n))
                .collect();
            pending.push((cte, name, count, deps));
        }
        let mut remaining = names.clone();
        while !pending.is_empty() {
            let Some(index) = pending
                .iter()
                .position(|(_, _, _, deps)| deps.iter().all(|other| !remaining.contains(other)))
            else {
                return Err(Error::InvalidSource(
                    "mutually recursive CTEs are unsupported".into(),
                ));
            };
            let (cte, name, count, _) = pending.remove(index);
            remaining.remove(&name);
            match count {
                0 => self.bind(cte, outer)?,
                1 => {
                    let start = self.bindings.len();
                    let result = self.recursive_union(cte, &name, outer);
                    self.bindings.truncate(start);
                    let result = result?;
                    self.bindings.push((name, result));
                }
                _ => {
                    return Err(Error::InvalidSource(format!(
                        "recursive CTE `{name}` references itself more than once"
                    )))
                }
            }
        }
        Ok(())
    }

    fn recursive_union(
        &mut self,
        cte: &Cte,
        name: &str,
        outer: Outer<'_>,
    ) -> Result<Option<Vec<SchemaColumn>>, Error> {
        let query = &cte.query;
        let SetExpr::SetOperation {
            left,
            right,
            op: SetOperator::Union,
            set_quantifier: SetQuantifier::All | SetQuantifier::Distinct | SetQuantifier::None,
        } = query.body.as_ref()
        else {
            return Err(Error::InvalidSource(format!(
                "recursive CTE `{name}` requires UNION or UNION ALL"
            )));
        };
        if references(left.as_ref()).names.iter().any(|n| n == name) {
            return Err(Error::InvalidSource(format!(
                "recursive CTE `{name}` references itself in its starting query"
            )));
        }
        if query.with.is_some() {
            if !references(right.as_ref()).names.iter().any(|n| n == name) {
                return Err(Error::InvalidSource(format!(
                    "recursive CTE `{name}` references itself in a nested WITH definition"
                )));
            }
            self.bind_with(query, outer)?;
        }
        if query.order_by.is_some() || query.limit_clause.is_some() || query.fetch.is_some() {
            return Err(Error::InvalidSource(format!(
                "recursive CTE `{name}` cannot order or limit the entire union"
            )));
        }
        check_join_side(right, name)?;
        let labels: Vec<_> = cte
            .alias
            .columns
            .iter()
            .map(|column| column.name.clone())
            .collect();
        let Some(seed) = self.term(left, &labels, outer)? else {
            return Ok(None);
        };
        let mut working = rename(columns(seed.clone()), &cte.alias)?;
        let step_labels: Vec<_> = working
            .iter()
            .map(|column| Ident::with_quote('"', &column.name))
            .collect();
        // A step can pass a nullable value to another column on the next
        // iteration. At most one transition to nullable per column is needed.
        for _ in 0..=working.len() {
            self.bindings.push((name.to_owned(), Some(working.clone())));
            let result = self.term(right, &step_labels, outer);
            self.bindings.pop();
            let Some(step) = result? else { return Ok(None) };
            let Some(fields) = combine(SetOperator::Union, seed.clone(), step, None)? else {
                return Ok(None);
            };
            let mut changed = false;
            for (index, (current, field)) in working.iter_mut().zip(fields).enumerate() {
                let merged = field.source_column;
                if current.user_type_name != merged.user_type_name {
                    return Err(Error::InvalidSource(format!(
                        "recursive CTE `{name}` column {} starts as {} but resolves to {}",
                        index + 1,
                        current.data_type,
                        merged.data_type
                    )));
                }
                if !current.nullable && merged.nullable {
                    current.nullable = true;
                    changed = true;
                }
            }
            if !changed {
                return Ok(Some(working));
            }
        }
        Ok(None)
    }

    // Explicit CTE columns give otherwise unnamed expressions positional
    // names. Keep the SELECT input namespace separate from these labels.
    fn term(&mut self, body: &SetExpr, labels: &[Ident], outer: Outer<'_>) -> Projection {
        let SetExpr::Select(select) = body else {
            return self.expression(body, None, outer);
        };
        let empty = joins::Sources::Joined(&[], &[], None);
        let visible = if select.from.is_empty() {
            outer.or(Some(&empty))
        } else {
            outer
        };
        if labels.is_empty()
            || select.projection.iter().any(|item| {
                matches!(
                    item,
                    SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..)
                )
            })
        {
            return self.expression(body, None, visible);
        }
        let mut named = select.clone();
        for (item, label) in named.projection.iter_mut().zip(labels) {
            if let SelectItem::UnnamedExpr(expr) = item {
                *item = SelectItem::ExprWithAlias {
                    expr: expr.clone(),
                    alias: label.clone(),
                };
            }
        }
        self.expression(&SetExpr::Select(named), None, visible)
    }
}
