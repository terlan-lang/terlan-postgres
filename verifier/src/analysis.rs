use super::{checked_statement, classification::*, projection::statement_projection_fields};
use crate::database::{
    statement_schema_projection, DatabaseSchemaSnapshot, SqlDatabaseProjectionColumn,
};
use serde::{Deserialize, Serialize};
use sqlparser::ast::{Expr, LimitClause, Query, Value, Visit, Visitor};
use std::ops::ControlFlow;

#[derive(Debug, Deserialize, PartialEq)]
pub(crate) enum ParameterType {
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
        .map(|schema| statement_schema_projection(&stmt, schema, &request.parameters))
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
    fn classifies_postgres_statement_kinds() {
        for (sql, kind) in [
            ("WITH found AS (SELECT 1) SELECT * FROM found", "select"),
            ("INSERT INTO users (id) VALUES (1)", "insert"),
            ("UPDATE users SET active = false", "update"),
            ("DELETE FROM users", "delete"),
            ("CREATE TABLE users (id INT)", "ddl"),
            ("BEGIN", "transaction"),
            ("SAVEPOINT before_write", "transaction"),
            (
                "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
                "transaction",
            ),
            ("EXPLAIN SELECT 1", "other"),
        ] {
            assert_eq!(analyze(sql, &[]).unwrap()["query_kind"], kind, "{sql}");
        }
    }

    #[test]
    fn preserves_cardinality_and_transaction_contracts() {
        for (sql, cardinality, transaction) in [
            (
                "SELECT id FROM users LIMIT 1",
                "optional_one",
                "autocommit_allowed",
            ),
            (
                "SELECT id FROM users FETCH FIRST 1 ROW ONLY",
                "optional_one",
                "autocommit_allowed",
            ),
            (
                "SELECT id FROM users FETCH FIRST 1 ROW WITH TIES",
                "many_rows",
                "autocommit_allowed",
            ),
            (
                "SELECT 'LIMIT 1' FROM users /* LIMIT 1 */",
                "many_rows",
                "autocommit_allowed",
            ),
            (
                "WITH u AS (SELECT id FROM users LIMIT 1) SELECT id FROM u",
                "many_rows",
                "autocommit_allowed",
            ),
            (
                "SELECT id FROM users FOR UPDATE",
                "many_rows",
                "active_transaction_required",
            ),
            (
                "UPDATE users SET active = false",
                "affected_rows",
                "autocommit_allowed",
            ),
            (
                "UPDATE users SET active = false RETURNING id",
                "many_rows",
                "autocommit_allowed",
            ),
        ] {
            let result = analyze(sql, &[]).unwrap();
            assert_eq!(result["cardinality"], cardinality, "{sql}");
            assert_eq!(result["transaction_requirement"], transaction, "{sql}");
        }
        for sql in [
            "SAVEPOINT before_write",
            "ROLLBACK TO SAVEPOINT before_write",
            "RELEASE SAVEPOINT before_write",
        ] {
            assert_eq!(
                analyze(sql, &[]).unwrap()["transaction_requirement"],
                "active_transaction_required",
                "{sql}"
            );
        }
        for sql in [
            "BEGIN",
            "COMMIT",
            "ROLLBACK",
            "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
        ] {
            assert_eq!(
                analyze(sql, &[]).unwrap()["transaction_requirement"],
                "vm_managed_control",
                "{sql}"
            );
        }
    }

    #[test]
    fn preserves_postgres_projection_names() {
        for (sql, fields) in [
            ("SELECT ID FROM users", json!(["id"])),
            ("SELECT id AS \"UserID\" FROM users", json!(["UserID"])),
            ("SELECT count(*) AS total FROM users", json!(["total"])),
            ("SELECT * FROM users", Value::Null),
            ("SELECT count(*) FROM users", Value::Null),
            (
                "DELETE FROM users RETURNING id, name",
                json!(["id", "name"]),
            ),
        ] {
            assert_eq!(
                analyze(sql, &[]).unwrap()["projection_fields"],
                fields,
                "{sql}"
            );
        }
        for sql in ["SELECT id, ID FROM users", "SELECT a.id, b.id FROM a, b"] {
            assert!(
                analyze(sql, &[])
                    .unwrap_err()
                    .contains("duplicate output name"),
                "{sql}"
            );
        }
        assert_eq!(
            analyze("SELECT id, \"ID\" FROM users", &[]).unwrap()["projection_fields"],
            json!(["id", "ID"])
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

#[cfg(test)]
mod outer_command_tests {
    use super::analyze_request;
    use serde_json::{json, Value};

    fn plan(sql: &str) -> Value {
        let request = json!({"sql":sql,"parameters":[]});
        let response = analyze_request(request.to_string().as_bytes())
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        serde_json::from_str(&response).unwrap()
    }

    #[test]
    fn with_uses_the_outer_commands_kind_cardinality_and_fields() {
        for (command, kind) in [
            ("INSERT INTO users (id) SELECT id FROM picked", "insert"),
            (
                "UPDATE users SET id = 2 WHERE id IN (SELECT id FROM picked)",
                "update",
            ),
            (
                "DELETE FROM users WHERE id IN (SELECT id FROM picked)",
                "delete",
            ),
        ] {
            let sql = format!("WITH picked AS (SELECT id FROM users LIMIT 1) {command}");
            let result = plan(&sql);
            assert_eq!(result["query_kind"], kind, "{sql}");
            assert_eq!(result["cardinality"], "affected_rows", "{sql}");
            assert!(result["projection_fields"].is_null());
            let returning = plan(&format!("{sql} RETURNING id AS saved"));
            assert_eq!(returning["query_kind"], kind);
            assert_eq!(returning["cardinality"], "many_rows");
            assert_eq!(returning["projection_fields"], json!(["saved"]));
        }
        let read = plan(
            "WITH gone AS (DELETE FROM users RETURNING id) SELECT id AS removed FROM gone LIMIT 1",
        );
        assert_eq!(read["query_kind"], "select");
        assert_eq!(read["cardinality"], "optional_one");
        assert_eq!(read["projection_fields"], json!(["removed"]));
    }

    #[test]
    fn nested_locks_propagate_but_nested_limits_do_not() {
        for sql in [
            "WITH picked AS (SELECT id FROM users LIMIT 1 FOR UPDATE) SELECT id FROM picked",
            "SELECT id FROM users WHERE EXISTS (SELECT id FROM other FOR SHARE)",
            "INSERT INTO users (id) SELECT id FROM other FOR SHARE",
            "UPDATE users SET id = (SELECT id FROM other LIMIT 1 FOR UPDATE)",
            "WITH picked AS (SELECT id FROM users FOR UPDATE SKIP LOCKED) DELETE FROM users WHERE id IN (SELECT id FROM picked)",
        ] {
            let result = plan(sql);
            assert_eq!(result["transaction_requirement"],"active_transaction_required","{sql}");
            assert_ne!(result["cardinality"],"optional_one","{sql}");
        }
        for sql in [
            "SELECT 'FOR UPDATE' AS text FROM users /* FOR SHARE */",
            "SELECT id FROM (SELECT id FROM users LIMIT 1) u",
            "(SELECT id FROM users LIMIT 1) UNION ALL SELECT id FROM users",
        ] {
            let result = plan(sql);
            assert_eq!(
                result["transaction_requirement"], "autocommit_allowed",
                "{sql}"
            );
            assert_eq!(result["cardinality"], "many_rows", "{sql}");
        }
        assert_eq!(
            plan("(SELECT id FROM users LIMIT 1)")["cardinality"],
            "optional_one"
        );
    }
}
