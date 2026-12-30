//! Check references independently of whether PostgreSQL must describe the output type.
use super::joins::{resolve_column as direct_column, Sources};
use super::{
    bindings, postgres_identifier_name, ParameterType, SchemaRelation, Select, SelectItem,
    SqlDatabaseValidationError,
};
use sqlparser::ast::{
    BinaryOperator, Expr, GroupByExpr, OrderBy, OrderByKind, Query, UnaryOperator, Value, Visit,
    Visitor,
};
use std::ops::ControlFlow;

/// The caller has resolved the visible physical tables in this SELECT.
pub(super) fn validate(
    select: &Select,
    order: Option<&OrderBy>,
    relation: Sources<'_>,
    alias: Option<&str>,
    parameters: &[ParameterType],
) -> Result<(), SqlDatabaseValidationError> {
    let mut refs = References {
        relation,
        alias,
        nested: 0,
        parameters,
        scope: Scope::Table,
        unresolved: false,
    };
    let mut labels = Vec::new();
    for item in &select.projection {
        match item {
            SelectItem::ExprWithAlias { expr, alias } => {
                labels.push(postgres_identifier_name(alias));
                refs.check(expr)?;
            }
            SelectItem::UnnamedExpr(expr) => {
                refs.check(expr)?;
                if let Expr::CompoundIdentifier(parts) = expr {
                    if let Some(id) = parts.last() {
                        labels.push(postgres_identifier_name(id));
                    }
                }
            }
            _ => {}
        }
    }
    for expr in select.selection.iter().chain(&select.having) {
        boolean_guard(expr, parameters)?;
        refs.check(expr)?;
    }
    // PostgreSQL accepts standalone output labels in these clauses, but not
    // inside expressions such as ORDER BY total + 1 or in WHERE and HAVING.
    let mut check_key = |expr: &Expr, grouping: bool| {
        if let Expr::Identifier(id) = expr {
            if labels.contains(&postgres_identifier_name(id)) {
                // GROUP BY prefers an input name. ORDER BY prefers the output label.
                if grouping && matches!(relation, Sources::Joined(..)) {
                    if let Err(error @ SqlDatabaseValidationError::AmbiguousColumn(_)) =
                        direct_column(expr, relation, alias)
                    {
                        return Err(error);
                    }
                }
                return Ok(());
            }
        }
        refs.check(expr)
    };
    if let GroupByExpr::Expressions(keys, _) = &select.group_by {
        for key in keys {
            check_key(key, true)?;
        }
    }
    if let Some(OrderByKind::Expressions(keys)) = order.map(|order| &order.kind) {
        for key in keys {
            check_key(&key.expr, false)?;
        }
    }
    Ok(())
}

/// A bare interpolation in a Boolean position must already be a Terlan Bool.
pub(super) fn boolean_guard(
    expr: &Expr,
    parameters: &[ParameterType],
) -> Result<(), SqlDatabaseValidationError> {
    if let Some(slot) = placeholder(expr) {
        bindings::check_slot(slot, "bool", parameters, || "Boolean condition".into())?;
    }
    Ok(())
}

/// Additional row bindings are local to the clause that introduces them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Table,
    Conflict,
    Returning,
}

/// Validate the outer expression even if its output type needs a live describe.
pub(super) fn write_reference(
    expr: &Expr,
    relation: &SchemaRelation,
    alias: Option<&str>,
    scope: Scope,
    parameters: &[ParameterType],
) -> Result<bool, SqlDatabaseValidationError> {
    check_reference(expr, Sources::One(relation), alias, scope, parameters)
}

pub(super) fn check_reference(
    expr: &Expr,
    relation: Sources<'_>,
    alias: Option<&str>,
    scope: Scope,
    parameters: &[ParameterType],
) -> Result<bool, SqlDatabaseValidationError> {
    let mut refs = References {
        relation,
        alias,
        nested: 0,
        parameters,
        scope,
        unresolved: false,
    };
    refs.check(expr)?;
    Ok(!refs.unresolved)
}

/// Validate every expression before projection inference can stop at an
/// unsupported expression. PostgreSQL 18 transition rows can be absent.
pub(super) fn returning(
    items: &[SelectItem],
    relation: &SchemaRelation,
    alias: Option<&str>,
    parameters: &[ParameterType],
) -> Result<bool, SqlDatabaseValidationError> {
    let mut resolved = true;
    for item in items {
        match item {
            SelectItem::ExprWithAlias { expr, .. } | SelectItem::UnnamedExpr(expr) => {
                resolved &= write_reference(expr, relation, alias, Scope::Returning, parameters)?;
            }
            SelectItem::QualifiedWildcard(
                sqlparser::ast::SelectItemQualifiedWildcardKind::ObjectName(name),
                _,
            ) if name.0.len() == 1 => {
                let qualifier = name.0[0].as_ident().map(postgres_identifier_name);
                if matches!(qualifier.as_deref(), Some("old" | "new"))
                    && qualifier.as_deref() != Some(alias.unwrap_or(&relation.name))
                {
                    resolved = false;
                } else {
                    super::validate_qualifier(name, relation, alias)?;
                }
            }
            _ => {}
        }
    }
    Ok(resolved)
}

struct References<'a> {
    parameters: &'a [ParameterType],
    relation: Sources<'a>,
    alias: Option<&'a str>,
    nested: usize,
    scope: Scope,
    unresolved: bool,
}

impl References<'_> {
    /// EXCLUDED supplies the target's column types in the update action.
    fn binding_alias(&self, column: &Expr) -> Option<&str> {
        match ungroup(column) {
            Expr::CompoundIdentifier(parts)
                if self.scope == Scope::Conflict
                    && parts.len() == 2
                    && postgres_identifier_name(&parts[0]) == "excluded" =>
            {
                Some("excluded")
            }
            _ => self.alias,
        }
    }

    /// Check direct column comparisons and thresholds on known calculations.
    fn operand(&self, column: &Expr, value: &Expr) -> Result<(), SqlDatabaseValidationError> {
        let Some(slot) = placeholder(value) else {
            return Ok(());
        };
        let column = ungroup(column);
        let alias = self.binding_alias(column);
        if let Ok(Some(stored)) = direct_column(column, self.relation, alias) {
            bindings::check(stored, value, self.parameters)?;
        } else if let Some((kind, _)) = calculation(column, self.relation, alias) {
            bindings::check_slot(slot, kind, self.parameters, || match kind {
                "int2" | "int4" | "int8" => format!("integer comparison ({kind})"),
                _ => format!("comparison ({kind})"),
            })?;
        }
        Ok(())
    }

    /// A single unknown operand takes its type from the known integer operand.
    fn integer_operand(
        &self,
        input: &Expr,
        value: &Expr,
    ) -> Result<(), SqlDatabaseValidationError> {
        let Some(slot) = placeholder(value) else {
            return Ok(());
        };
        if let Some((kind @ ("int2" | "int4" | "int8"), _)) =
            scalar(input, self.relation, self.binding_alias(input))
        {
            bindings::check_slot(slot, kind, self.parameters, || {
                format!("integer arithmetic ({kind})")
            })?;
        }
        Ok(())
    }

    // Check direct result parameters independently of projection inference.
    // In particular, WHERE expressions and later fields after an unresolved
    // projection still need these checks. Nested queries have their own scope.
    fn conditional(&self, expr: &Expr) -> Result<(), SqlDatabaseValidationError> {
        if let Expr::Case {
            operand,
            conditions,
            ..
        } = expr
        {
            for arm in conditions {
                if let Some(key) = operand {
                    self.operand(key, &arm.condition)?;
                    self.operand(&arm.condition, key)?;
                } else if let Expr::Value(value) = ungroup(&arm.condition) {
                    if let sqlparser::ast::Value::Placeholder(slot) = &value.value {
                        bindings::check_slot(slot, "bool", self.parameters, || {
                            "CASE condition".into()
                        })?;
                    }
                }
            }
        }
        if matches!(expr, Expr::Case { .. } | Expr::Function(_)) {
            if let Some(((kind, _), slots)) = branch_plan(expr, self.relation, self.alias) {
                for slot in slots {
                    bindings::check_slot(slot, kind, self.parameters, || {
                        format!("conditional result ({kind})")
                    })?;
                }
            }
        }
        Ok(())
    }

    fn comparison(&self, expr: &Expr) -> Result<(), SqlDatabaseValidationError> {
        use sqlparser::ast::BinaryOperator::{Eq, Gt, GtEq, Lt, LtEq, NotEq};
        let pair = |left: &Expr, right: &Expr| {
            self.operand(left, right)?;
            self.operand(right, left)
        };
        match expr {
            Expr::BinaryOp {
                left,
                op:
                    op @ (BinaryOperator::Arrow | BinaryOperator::LongArrow | BinaryOperator::Question),
                right,
            } if document_source(left, self.relation, self.binding_alias(left))
                .is_some_and(|(kind, _)| kind == "jsonb" || *op != BinaryOperator::Question) =>
            {
                // PostgreSQL resolves an untyped selector to text. A bound array
                // index needs an explicit integer cast to select that overload.
                if let Some(slot) = placeholder(right) {
                    bindings::check_slot(slot, "text", self.parameters, || {
                        "JSON key (cast an array index to integer)".into()
                    })?;
                }
                Ok(())
            }
            Expr::BinaryOp {
                left,
                op: BinaryOperator::And | BinaryOperator::Or,
                right,
            } => {
                boolean_guard(left, self.parameters)?;
                boolean_guard(right, self.parameters)
            }
            Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr,
            }
            | Expr::IsTrue(expr)
            | Expr::IsNotTrue(expr)
            | Expr::IsFalse(expr)
            | Expr::IsNotFalse(expr)
            | Expr::IsUnknown(expr)
            | Expr::IsNotUnknown(expr) => boolean_guard(expr, self.parameters),
            Expr::Like {
                expr,
                pattern,
                any: false,
                ..
            }
            | Expr::ILike {
                expr,
                pattern,
                any: false,
                ..
            } => {
                for input in [expr, pattern] {
                    if let Some(slot) = placeholder(input) {
                        bindings::check_slot(slot, "text", self.parameters, || {
                            "text pattern".into()
                        })?;
                    }
                }
                Ok(())
            }
            Expr::BinaryOp {
                left,
                op: Eq | NotEq | Gt | GtEq | Lt | LtEq,
                right,
            }
            | Expr::IsDistinctFrom(left, right)
            | Expr::IsNotDistinctFrom(left, right) => pair(left, right),
            Expr::BinaryOp { left, op, right } if integer_operator(op) => {
                self.integer_operand(left, right)?;
                self.integer_operand(right, left)
            }
            Expr::Function(_) => {
                if let Some((left, Some(right))) = integer_call(expr) {
                    for (input, value) in [(left, right), (right, left)] {
                        if let Some(slot) = placeholder(value) {
                            if let Some((kind @ ("int4" | "int8"), _)) =
                                scalar(input, self.relation, self.binding_alias(input))
                            {
                                bindings::check_slot(slot, kind, self.parameters, || {
                                    format!("integer function argument ({kind})")
                                })?;
                            }
                        }
                    }
                }
                Ok(())
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                pair(expr, low)?;
                pair(expr, high)
            }
            Expr::InList { expr, list, .. } => list.iter().try_for_each(|item| pair(expr, item)),
            _ => Ok(()),
        }
    }

    fn check(&mut self, expr: &Expr) -> Result<(), SqlDatabaseValidationError> {
        match expr.visit(self) {
            ControlFlow::Break(error) => Err(error),
            ControlFlow::Continue(()) => Ok(()),
        }
    }
}

impl Visitor for References<'_> {
    type Break = SqlDatabaseValidationError;

    // Subqueries introduce new bindings. Do not resolve them against the outer table.
    fn pre_visit_query(&mut self, _: &Query) -> ControlFlow<Self::Break> {
        self.nested += 1;
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &Query) -> ControlFlow<Self::Break> {
        self.nested -= 1;
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<Self::Break> {
        if self.nested != 0 {
            return ControlFlow::Continue(());
        }
        if !self.parameters.is_empty() {
            if let Some(call) = builtin_call(expr) {
                for (input, kind) in call.strict.into_iter().flatten() {
                    if let Some(slot) = placeholder(input) {
                        if let Err(error) =
                            bindings::check_slot(slot, kind, self.parameters, || match kind {
                                "text" => "text function argument".into(),
                                _ => format!("integer function argument ({kind})"),
                            })
                        {
                            return ControlFlow::Break(error);
                        }
                    }
                }
            }
            if let Err(error) = self.comparison(expr).and_then(|_| self.conditional(expr)) {
                return ControlFlow::Break(error);
            }
        }
        if self.scope == Scope::Conflict {
            match expr {
                Expr::CompoundIdentifier(parts)
                    if parts.len() == 2 && postgres_identifier_name(&parts[0]) == "excluded" =>
                {
                    return match direct_column(expr, self.relation, Some("excluded")) {
                        Ok(_) => ControlFlow::Continue(()),
                        Err(error) => ControlFlow::Break(error),
                    };
                }
                Expr::Identifier(id) if postgres_identifier_name(id) == "excluded" => {
                    return ControlFlow::Continue(())
                }
                _ => {}
            }
        }
        if self.scope == Scope::Returning {
            if let Expr::CompoundIdentifier(parts) = expr {
                if let [owner, column] = parts.as_slice() {
                    let qualifier = postgres_identifier_name(owner);
                    if matches!(qualifier.as_str(), "old" | "new")
                        && !self.relation.whole_row(&qualifier, self.alias)
                    {
                        self.unresolved = true;
                        if let Err(error) =
                            direct_column(&Expr::Identifier(column.clone()), self.relation, None)
                        {
                            return ControlFlow::Break(error);
                        }
                        return ControlFlow::Continue(());
                    }
                }
            }
        }
        let id = match expr {
            Expr::Identifier(id) => Some(id),
            Expr::CompoundIdentifier(parts) => parts.last(),
            _ => None,
        };
        if let Some(id) = id {
            let name = postgres_identifier_name(id);
            // Catalog snapshots omit heap system columns and whole-row bindings.
            if matches!(
                name.as_str(),
                "ctid" | "xmin" | "xmax" | "cmin" | "cmax" | "tableoid"
            ) || (matches!(expr, Expr::Identifier(_))
                && (self.relation.whole_row(&name, self.alias)
                    || (self.scope == Scope::Returning && matches!(name.as_str(), "old" | "new")))
                && !self.relation.has_column(&name))
            {
                self.unresolved = true;
                return ControlFlow::Continue(());
            }
        }
        if let Err(error) = direct_column(expr, self.relation, self.alias) {
            return ControlFlow::Break(error);
        }
        ControlFlow::Continue(())
    }
}

fn ungroup(mut expr: &Expr) -> &Expr {
    while let Expr::Nested(inner) = expr {
        expr = inner;
    }
    expr
}

fn placeholder(expr: &Expr) -> Option<&str> {
    match ungroup(expr) {
        Expr::Value(value) => match &value.value {
            Value::Placeholder(slot) => Some(slot),
            _ => None,
        },
        _ => None,
    }
}

fn integer_operator(op: &BinaryOperator) -> bool {
    use BinaryOperator::{Divide, Minus, Modulo, Multiply, Plus};
    matches!(op, Plus | Minus | Multiply | Divide | Modulo)
}

/// Integer operators are strict. A NULL operand propagates, while bound
/// Terlan scalars cannot be null. Two unknown inputs do not identify an operator.
fn arithmetic(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    let Expr::BinaryOp { left, op, right } = ungroup(expr) else {
        return None;
    };
    if !integer_operator(op) {
        return None;
    }
    integer_pair(left, right, relation, alias)
}

fn integer_pair(
    left: &Expr,
    right: &Expr,
    relation: Sources<'_>,
    alias: Option<&str>,
) -> Option<Shape> {
    let operand = |expr: &Expr| {
        if placeholder(expr).is_some() {
            Some(("unknown", false))
        } else {
            scalar(expr, relation, alias)
        }
    };
    let (a, left_null) = operand(left)?;
    let (b, right_null) = operand(right)?;
    let kind = common_type(a, b)?;
    matches!(kind, "int2" | "int4" | "int8").then_some((kind, left_null || right_null))
}

fn common_type(a: &'static str, b: &'static str) -> Option<&'static str> {
    match (a, b) {
        ("unknown", other) | (other, "unknown") => Some(other),
        (prior, other) if prior == other => Some(prior),
        ("int2" | "int4", "int8") | ("int8", "int2" | "int4") => Some("int8"),
        ("int2", "int4") | ("int4", "int2") => Some("int4"),
        _ => None,
    }
}

/// A scalar type with SQL nullability. Leave custom operators, conversions
/// and unknown expression types to PostgreSQL rather than guessing a decoder.
type Shape = (&'static str, bool);

fn scalar(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    let expr = ungroup(expr);
    if let Some(column) = direct_column(expr, relation, alias).ok()? {
        if column.user_type_schema != "pg_catalog" {
            return None;
        }
        let kind = match column.user_type_name.as_str() {
            "int2" => "int2",
            "int4" => "int4",
            "int8" => "int8",
            "text" => "text",
            "bool" => "bool",
            _ => return None,
        };
        return Some((kind, column.nullable));
    }
    if let Expr::Value(value) = expr {
        return match &value.value {
            Value::Null => Some(("unknown", true)),
            Value::SingleQuotedString(_) => Some(("text", false)),
            Value::Boolean(_) => Some(("bool", false)),
            Value::Number(n, false) if n.parse::<i32>().is_ok() => Some(("int4", false)),
            Value::Number(n, false) if n.parse::<i64>().is_ok() => Some(("int8", false)),
            _ => None,
        };
    }
    calculation(expr, relation, alias)
}

/// Comparisons propagate SQL NULL. Truth tests, null-safe equality and
/// existence always return a Boolean even when their inputs are absent.
fn predicate(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    use BinaryOperator::{And, Eq, Gt, GtEq, Lt, LtEq, NotEq, Or};
    let operand = |value: &Expr| {
        if placeholder(value).is_some() {
            Some(("unknown", false))
        } else {
            scalar(value, relation, alias)
        }
    };
    let boolean = |value: &Expr| {
        let (kind, nullable) = operand(value)?;
        matches!(kind, "bool" | "unknown").then_some(nullable)
    };
    let nullable = match ungroup(expr) {
        Expr::IsNull(_)
        | Expr::IsNotNull(_)
        | Expr::IsTrue(_)
        | Expr::IsNotTrue(_)
        | Expr::IsFalse(_)
        | Expr::IsNotFalse(_)
        | Expr::IsUnknown(_)
        | Expr::IsNotUnknown(_)
        | Expr::IsDistinctFrom(_, _)
        | Expr::IsNotDistinctFrom(_, _)
        | Expr::Exists { .. } => false,
        Expr::UnaryOp {
            op: UnaryOperator::Not,
            expr,
        } => boolean(expr)?,
        Expr::BinaryOp {
            left,
            op: And | Or,
            right,
        } => boolean(left)? | boolean(right)?,
        Expr::BinaryOp {
            left,
            op: Eq | NotEq | Gt | GtEq | Lt | LtEq,
            right,
        } => {
            let (a, x) = operand(left)?;
            let (b, y) = operand(right)?;
            common_type(a, b)?;
            x || y
        }
        Expr::Like {
            expr,
            pattern,
            escape_char,
            any: false,
            ..
        }
        | Expr::ILike {
            expr,
            pattern,
            escape_char,
            any: false,
            ..
        } => {
            let mut nullable = false;
            for value in [expr, pattern].into_iter().chain(escape_char) {
                let ("text" | "unknown", absent) = operand(value)? else {
                    return None;
                };
                nullable |= absent;
            }
            nullable
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            let (kind, x) = operand(expr)?;
            let (a, y) = operand(low)?;
            let (b, z) = operand(high)?;
            common_type(common_type(kind, a)?, b)?;
            x || y || z
        }
        Expr::InList { expr, list, .. } => {
            let (mut kind, mut nullable) = operand(expr)?;
            for item in list {
                let (next, absent) = operand(item)?;
                kind = common_type(kind, next)?;
                nullable |= absent;
            }
            nullable
        }
        _ => return None,
    };
    Some(("bool", nullable))
}

/// Only plain calls of built-in names can use the offline signatures.
fn plain_call(expr: &Expr) -> Option<(String, &[sqlparser::ast::FunctionArg])> {
    use sqlparser::ast::FunctionArguments;
    let Expr::Function(call) = expr else {
        return None;
    };
    if call.over.is_some()
        || call.filter.is_some()
        || !call.within_group.is_empty()
        || call.null_treatment.is_some()
        || call.uses_odbc_syntax
        || !matches!(call.parameters, FunctionArguments::None)
    {
        return None;
    }
    let name = match call.name.0.as_slice() {
        [name] => name,
        [schema, name] if postgres_identifier_name(schema.as_ident()?) == "pg_catalog" => name,
        _ => return None,
    };
    let FunctionArguments::List(args) = &call.args else {
        return None;
    };
    if args.duplicate_treatment.is_some() || !args.clauses.is_empty() {
        return None;
    }
    Some((postgres_identifier_name(name.as_ident()?), &args.args))
}

/// Only fixed, NULL-propagating slots constrain bindings and result nullability.
/// The reference visitor still checks every operand of a variadic call.
struct BuiltinCall<'a> {
    strict: [Option<(&'a Expr, &'static str)>; 3],
    output: &'static str,
}

fn builtin_call(expr: &Expr) -> Option<BuiltinCall<'_>> {
    use sqlparser::ast::{FunctionArg::Unnamed, FunctionArgExpr::Expr as Arg};
    // Bare substr uses a dedicated node. The qualified call is a regular function.
    if let Expr::Substring {
        expr,
        substring_from: Some(start),
        substring_for: length,
        shorthand: true,
        special: true,
    } = expr
    {
        return Some(BuiltinCall {
            strict: [
                Some((expr, "text")),
                Some((start, "int4")),
                length.as_deref().map(|n| (n, "int4")),
            ],
            output: "text",
        });
    }
    if let Expr::Trim {
        expr,
        trim_what: None,
        trim_characters: None,
        ..
    } = expr
    {
        return Some(BuiltinCall {
            strict: [Some((expr, "text")), None, None],
            output: "text",
        });
    }
    let (name, args) = plain_call(expr)?;
    let [Unnamed(Arg(first)), rest @ ..] = args else {
        return None;
    };
    if matches!(
        name.as_str(),
        "concat" | "concat_ws" | "num_nulls" | "num_nonnulls"
    ) {
        if !rest.iter().all(|arg| matches!(arg, Unnamed(Arg(_)))) {
            return None;
        }
        let separator = name == "concat_ws";
        if separator && rest.is_empty() {
            return None;
        }
        return Some(BuiltinCall {
            strict: [separator.then_some((first, "text")), None, None],
            output: if name == "concat" || separator {
                "text"
            } else {
                "int4"
            },
        });
    }
    let (second, third, output) = match (name.as_str(), rest) {
        ("lower" | "upper" | "btrim" | "ltrim" | "rtrim" | "reverse", []) => (None, None, "text"),
        ("length" | "char_length" | "character_length" | "ascii", []) => (None, None, "int4"),
        ("left" | "right" | "repeat" | "substr", [Unnamed(Arg(n))]) => {
            (Some((n, "int4")), None, "text")
        }
        ("strpos", [Unnamed(Arg(text))]) => (Some((text, "text")), None, "int4"),
        ("starts_with", [Unnamed(Arg(text))]) => (Some((text, "text")), None, "bool"),
        ("textcat", [Unnamed(Arg(text))]) => (Some((text, "text")), None, "text"),
        ("substr", [Unnamed(Arg(start)), Unnamed(Arg(len))]) => {
            (Some((start, "int4")), Some((len, "int4")), "text")
        }
        ("replace", [Unnamed(Arg(from)), Unnamed(Arg(to))]) => {
            (Some((from, "text")), Some((to, "text")), "text")
        }
        _ => return None,
    };
    Some(BuiltinCall {
        strict: [Some((first, "text")), second, third],
        output,
    })
}

/// ABS retains the integer width. Two smallints, or a smallint and an
/// unknown argument, cannot select a unique GCD or LCM overload.
fn integer_call(expr: &Expr) -> Option<(&Expr, Option<&Expr>)> {
    use sqlparser::ast::{FunctionArg::Unnamed, FunctionArgExpr::Expr as Arg};
    let (name, args) = plain_call(expr)?;
    match (name.as_str(), args) {
        ("abs", [Unnamed(Arg(value))]) => Some((value, None)),
        ("gcd" | "lcm", [Unnamed(Arg(a)), Unnamed(Arg(b))]) => Some((a, Some(b))),
        _ => None,
    }
}

fn integer_result(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    let (left, right) = integer_call(ungroup(expr))?;
    if let Some(right) = right {
        let (kind, nullable) = integer_pair(left, right, relation, alias)?;
        return matches!(kind, "int4" | "int8").then_some((kind, nullable));
    }
    let (kind, nullable) = scalar(left, relation, alias)?;
    matches!(kind, "int2" | "int4" | "int8").then_some((kind, nullable))
}

/// Only strict arguments propagate NULL. A binding takes its fixed slot's type.
/// Other overloads, including lower(range) and length(bytea), need a live catalog.
fn builtin_result(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    let call = builtin_call(ungroup(expr))?;
    let mut nullable = false;
    for (input, expected) in call.strict.into_iter().flatten() {
        if placeholder(input).is_some() {
            continue;
        }
        let (actual, absent) =
            if let Some(column) = direct_column(ungroup(input), relation, alias).ok()? {
                if column.user_type_schema != "pg_catalog" {
                    return None;
                }
                (column.user_type_name.as_str(), column.nullable)
            } else {
                scalar(input, relation, alias)?
            };
        match (expected, actual) {
            (_, "unknown")
            | ("text", "text" | "varchar" | "bpchar")
            | ("int4", "int2" | "int4") => {}
            _ => return None,
        }
        nullable |= absent;
    }
    Some((call.output, nullable))
}

/// Resolve document storage without treating an unrelated user type named
/// json as a built-in or enabling equality on ordinary PostgreSQL json.
fn document_source(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    let expr = ungroup(expr);
    if let Some(column) = direct_column(expr, relation, alias).ok()? {
        if column.user_type_schema != "pg_catalog" {
            return None;
        }
        return match column.user_type_name.as_str() {
            "json" => Some(("json", column.nullable)),
            "jsonb" => Some(("jsonb", column.nullable)),
            _ => None,
        };
    }
    if matches!(
        expr,
        Expr::BinaryOp {
            op: BinaryOperator::Arrow,
            ..
        }
    ) {
        return document_result(expr, relation, alias);
    }
    None
}

/// Missing keys, wrong container kinds and out-of-range indices all yield
/// SQL NULL. Existence tests instead return false for an absent key.
fn document_result(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    use sqlparser::ast::{
        BinaryOperator::{Arrow, LongArrow, Question},
        DataType,
        FunctionArg::Unnamed,
        FunctionArgExpr::Expr as Arg,
    };
    match ungroup(expr) {
        Expr::BinaryOp {
            left,
            op: op @ (Arrow | LongArrow | Question),
            right,
        } => {
            let (kind, nullable) = document_source(left, relation, alias)?;
            let (selector, absent) = match ungroup(right) {
                Expr::Cast {
                    expr,
                    data_type: DataType::Int(None) | DataType::Integer(None) | DataType::Int4(None),
                    ..
                } if placeholder(expr).is_some() => ("int4", false),
                input if placeholder(input).is_some() => ("text", false),
                input => scalar(input, relation, alias)?,
            };
            match op {
                Question if kind == "jsonb" && matches!(selector, "text" | "unknown") => {
                    Some(("bool", nullable || absent))
                }
                Arrow | LongArrow if matches!(selector, "text" | "int2" | "int4" | "unknown") => {
                    Some((if *op == Arrow { kind } else { "text" }, true))
                }
                _ => None,
            }
        }
        Expr::Function(_) => {
            let (name, args) = plain_call(expr)?;
            let [Unnamed(Arg(input))] = args else {
                return None;
            };
            let (kind, nullable) = document_source(input, relation, alias)?;
            match (name.as_str(), kind) {
                ("json_typeof", "json") | ("jsonb_typeof", "jsonb") => Some(("text", nullable)),
                ("json_array_length", "json") | ("jsonb_array_length", "jsonb") => {
                    Some(("int4", nullable))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// A timestamp's text output preserves NULL. Formatting can also yield
/// NULL for infinite timestamps or an empty format, even on required columns.
fn temporal_text(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    use sqlparser::ast::{DataType, FunctionArg::Unnamed, FunctionArgExpr::Expr as Arg};
    let timestamp = |value: &Expr| {
        let column = direct_column(ungroup(value), relation, alias).ok()??;
        (column.user_type_schema == "pg_catalog"
            && matches!(column.user_type_name.as_str(), "timestamp" | "timestamptz"))
        .then_some(column.nullable)
    };
    let expr = ungroup(expr);
    if let Expr::Cast {
        expr,
        data_type: DataType::Text,
        ..
    } = expr
    {
        return Some(("text", timestamp(expr)?));
    }
    let (name, args) = plain_call(expr)?;
    let [Unnamed(Arg(value)), Unnamed(Arg(format))] = args else {
        return None;
    };
    if name != "to_char" || scalar(format, relation, alias)?.0 != "text" {
        return None;
    }
    if let Some((function, args)) = plain_call(ungroup(value)) {
        let [Unnamed(Arg(zone)), Unnamed(Arg(input))] = args else {
            return None;
        };
        if function != "timezone" || scalar(zone, relation, alias)?.0 != "text" {
            return None;
        }
        timestamp(input)?;
    } else {
        timestamp(value)?;
    }
    Some(("text", true))
}

/// Infer only supported expressions, keeping ordinary projections separate.
fn calculation(expr: &Expr, relation: Sources<'_>, alias: Option<&str>) -> Option<Shape> {
    arithmetic(expr, relation, alias)
        .or_else(|| document_result(expr, relation, alias))
        .or_else(|| integer_result(expr, relation, alias))
        .or_else(|| builtin_result(expr, relation, alias))
        .or_else(|| temporal_text(expr, relation, alias))
        .or_else(|| predicate(expr, relation, alias))
        .or_else(|| branch_plan(expr, relation, alias).map(|(shape, _)| shape))
}

/// A bound Terlan scalar is non-null, but the server infers its SQL type
/// from its siblings. Do not assign a type from the parameter alone.
fn branch_plan<'a>(
    expr: &'a Expr,
    relation: Sources<'_>,
    alias: Option<&str>,
) -> Option<(Shape, Vec<&'a str>)> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let mut kind = "unknown";
    let mut slots = Vec::new();
    let mut merge = |input: &'a Expr| {
        if let Some(slot) = placeholder(input) {
            slots.push(slot);
            return Some(false);
        }
        let (next, nullable) = scalar(input, relation, alias)?;
        kind = common_type(kind, next)?;
        Some(nullable)
    };
    let nullable = match ungroup(expr) {
        Expr::Case {
            conditions,
            else_result,
            ..
        } => {
            let mut nullable = else_result.is_none();
            for arm in conditions {
                nullable |= merge(&arm.result)?;
            }
            if let Some(other) = else_result {
                nullable |= merge(other)?;
            }
            nullable
        }
        Expr::Function(call) => {
            let [name] = call.name.0.as_slice() else {
                return None;
            };
            let name = name.as_ident()?;
            if name.quote_style.is_some()
                || !name.value.eq_ignore_ascii_case("coalesce")
                || call.over.is_some()
                || call.filter.is_some()
                || !call.within_group.is_empty()
            {
                return None;
            }
            let FunctionArguments::List(args) = &call.args else {
                return None;
            };
            if args.args.is_empty()
                || args.duplicate_treatment.is_some()
                || !args.clauses.is_empty()
            {
                return None;
            }
            let mut nullable = true;
            for arg in &args.args {
                let FunctionArg::Unnamed(FunctionArgExpr::Expr(input)) = arg else {
                    return None;
                };
                nullable &= merge(input)?;
            }
            nullable
        }
        _ => return None,
    };
    if kind == "unknown" && !slots.is_empty() {
        return None;
    }
    Some((
        (if kind == "unknown" { "text" } else { kind }, nullable),
        slots,
    ))
}

/// Describe known calculations in SELECT and RETURNING, and aggregates in SELECT.
/// The output ordinal belongs to the SELECT list, not the table catalog.
pub(super) fn computed(
    expr: &Expr,
    select: Option<&Select>,
    relation: Sources<'_>,
    alias: Option<&str>,
    output: &str,
    ordinal: usize,
) -> Option<super::SchemaColumn> {
    use sqlparser::ast::DataType;
    let (function, text) = match ungroup(expr) {
        Expr::Cast {
            expr,
            data_type: DataType::Text,
            ..
        } => (expr.as_ref(), true),
        other => (other, false),
    };
    let (kind, nullable) = if matches!(function, Expr::Value(_)) {
        scalar(function, relation, alias)?
    } else if let Some(shape) = calculation(function, relation, alias) {
        shape
    } else {
        aggregate(function, select?, relation, alias, text)?
    };
    let kind = if text { "text" } else { kind };
    let sql = match kind {
        "int2" => "smallint",
        "int4" => "integer",
        "int8" => "bigint",
        "text" => "text",
        "bool" => "boolean",
        "json" | "jsonb" => kind,
        _ => return None,
    };
    Some(super::SchemaColumn {
        name: output.into(),
        ordinal: ordinal.try_into().ok()?,
        data_type: sql.into(),
        user_type_schema: "pg_catalog".into(),
        user_type_name: kind.into(),
        nullable,
        default: None,
        identity: false,
        identity_generation: None,
        generated: false,
        generation_expression: None,
    })
}

fn aggregate(
    function: &Expr,
    select: &Select,
    relation: Sources<'_>,
    alias: Option<&str>,
    text: bool,
) -> Option<Shape> {
    use sqlparser::ast::{FunctionArg, FunctionArgExpr, FunctionArguments};
    let Expr::Function(call) = ungroup(function) else {
        return None;
    };
    let name = match call.name.0.as_slice() {
        [name] => postgres_identifier_name(name.as_ident()?),
        [schema, name] if postgres_identifier_name(schema.as_ident()?) == "pg_catalog" => {
            postgres_identifier_name(name.as_ident()?)
        }
        _ => return None,
    };
    let FunctionArguments::List(args) = &call.args else {
        return None;
    };
    let [FunctionArg::Unnamed(arg)] = args.args.as_slice() else {
        return None;
    };
    match (name.as_str(), arg) {
        ("count", FunctionArgExpr::Wildcard) => Some(("int8", false)),
        ("count", FunctionArgExpr::Expr(input)) => {
            if direct_column(ungroup(input), relation, alias)
                .ok()?
                .is_none()
            {
                calculation(input, relation, alias)?;
            }
            Some(("int8", false))
        }
        ("sum" | "min" | "max", FunctionArgExpr::Expr(input)) if call.over.is_none() => {
            if matches!(ungroup(input), Expr::Value(_)) {
                return None;
            }
            let (input_type, nullable) = scalar(input, relation, alias)?;
            let kind = match (name.as_str(), input_type) {
                ("sum", "int2" | "int4") => "int8",
                ("sum", "int8") if text => "text",
                ("min" | "max", "int2" | "int4" | "int8" | "text") => input_type,
                _ => return None,
            };
            // Global aggregates and filtered groups may have no inputs.
            let grouped = matches!(&select.group_by, GroupByExpr::Expressions(keys, modifiers)
                if !keys.is_empty() && modifiers.is_empty()
                    && keys.iter().all(|key| matches!(key, Expr::Identifier(_) | Expr::CompoundIdentifier(_))));
            Some((kind, nullable || !grouped || call.filter.is_some()))
        }
        _ => None,
    }
}
