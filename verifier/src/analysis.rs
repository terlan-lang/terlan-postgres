use super::{checked_statement, classification::*, projection::statement_projection_fields};
use crate::database::{
    statement_schema_projection, DatabaseSchemaSnapshot, SqlDatabaseProjectionColumn,
};
use serde::{Deserialize, Serialize};
use sqlparser::ast::{Expr, LimitClause, Query, Value, Visit, Visitor};
use std::ops::ControlFlow;

#[derive(Deserialize, PartialEq)]
enum ParameterType {
    Int,
    Float,
    Number,
    Binary,
    Bool,
}

#[derive(Deserialize)]
struct Request {
    sql: String,
    parameters: Vec<ParameterType>,
    schema: Option<DatabaseSchemaSnapshot>,
}

#[derive(Serialize)]
struct Analysis {
    query_kind: SqlQueryKind,
    transaction_requirement: SqlTransactionRequirement,
    cardinality: SqlCardinality,
    projection_fields: Option<Vec<String>>,
    schema_projection: Option<Vec<SqlDatabaseProjectionColumn>>,
}

/// JSON request and response used by the native CLI and the Wasm host.
pub fn analyze_request(bytes: &[u8]) -> Result<String, String> {
    let request: Request = serde_json::from_slice(bytes).map_err(|err| err.to_string())?;
    let stmt = checked_statement(&request.sql, request.parameters.len())?;
    if let ControlFlow::Break(error) = stmt.visit(&mut RowCounts(&request.parameters)) {
        return Err(error);
    }
    let schema_projection = request
        .schema
        .as_ref()
        .map(|schema| statement_schema_projection(&stmt, schema))
        .transpose()
        .map_err(|err| err.message())?
        .flatten();
    let projection_fields = match &schema_projection {
        Some(columns) => Some(
            columns
                .iter()
                .map(|column| column.output_name.clone())
                .collect(),
        ),
        None => statement_projection_fields(&stmt).map_err(|err| err.message())?,
    };
    let result = Analysis {
        schema_projection,
        query_kind: classify_statement(&stmt),
        transaction_requirement: statement_transaction_requirement(&stmt),
        cardinality: statement_cardinality(&stmt),
        projection_fields,
    };
    serde_json::to_string(&result).map_err(|err| err.to_string())
}

struct RowCounts<'a>(&'a [ParameterType]);

impl RowCounts<'_> {
    fn check(&self, mut expr: &Expr, clause: &str) -> ControlFlow<String> {
        while let Expr::Nested(inner) = expr {
            expr = inner;
        }
        if let Expr::Value(value) = expr {
            if let Value::Placeholder(slot) = &value.value {
                // checked_statement has validated the one-based slot bounds.
                if let Some(index) = slot.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) {
                    if self.0[index - 1] == ParameterType::Bool {
                        return ControlFlow::Break(format!(
                            "SQL parameter {slot} has type Bool in {clause}; expected a row count"
                        ));
                    }
                }
            }
        }
        ControlFlow::Continue(())
    }
}

impl Visitor for RowCounts<'_> {
    type Break = String;

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<String> {
        if let Some(LimitClause::LimitOffset { limit, offset, .. }) = &query.limit_clause {
            if let Some(limit) = limit {
                self.check(limit, "LIMIT")?;
            }
            if let Some(offset) = offset {
                self.check(&offset.value, "OFFSET")?;
            }
        }
        if let Some(quantity) = query
            .fetch
            .as_ref()
            .and_then(|fetch| fetch.quantity.as_ref())
        {
            self.check(quantity, "FETCH")?;
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn analyze(sql: &str, slots: &[&str]) -> Result<Value, String> {
        let request = json!({"sql": sql, "parameters": slots});
        let output = analyze_request(request.to_string().as_bytes())?;
        Ok(serde_json::from_str(&output).unwrap())
    }

    #[test]
    fn returns_wrapper_metadata() {
        assert_eq!(
            analyze(
                "SELECT id AS \"UserID\" FROM users WHERE active = $1 LIMIT 1 FOR UPDATE",
                &["Bool"]
            )
            .unwrap(),
            json!({"query_kind":"select","cardinality":"optional_one","transaction_requirement":"active_transaction_required","projection_fields":["UserID"],"schema_projection":null})
        );
        assert_eq!(
            analyze("UPDATE users SET active = $1", &["Bool"]).unwrap()["cardinality"],
            "affected_rows"
        );
        assert_eq!(
            analyze("DELETE FROM users RETURNING id", &[]).unwrap()["projection_fields"],
            json!(["id"])
        );
    }

    #[test]
    fn resolves_wildcards_and_reports_missing_columns_from_the_snapshot() {
        let column = json!({"name":"id","ordinal":1,"dataType":"bigint","userTypeSchema":"pg_catalog",
            "userTypeName":"int8","nullable":false,"identity":false,"generated":false});
        let schema =
            json!({"relations":[{"schema":"public","name":"accounts","columns":[column]}]});
        let request = |sql: &str| json!({"sql":sql,"parameters":[],"schema":schema}).to_string();
        let result: Value = serde_json::from_str(
            &analyze_request(request("SELECT * FROM accounts").as_bytes()).unwrap(),
        )
        .unwrap();
        assert_eq!(result["projection_fields"], json!(["id"]));
        assert_eq!(
            result["schema_projection"][0]["source_column"]["userTypeName"],
            "int8"
        );
        assert!(
            analyze_request(request("SELECT missing FROM accounts").as_bytes())
                .unwrap_err()
                .contains("unknown column `missing` on relation `public.accounts`")
        );
    }

    #[test]
    fn checks_row_counts_in_nested_queries() {
        assert!(analyze("SELECT * FROM (SELECT 1 LIMIT ($1)) q", &["Bool"])
            .unwrap_err()
            .contains("type Bool in LIMIT"));
        assert!(analyze("SELECT 1 OFFSET $1", &["Int"]).is_ok());
        assert!(analyze("SELECT 1 LIMIT CASE WHEN $1 THEN 2 ELSE 1 END", &["Bool"]).is_ok());
    }
}
