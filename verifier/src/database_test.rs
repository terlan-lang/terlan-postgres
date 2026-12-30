use super::*;

fn snapshot() -> DatabaseSchemaSnapshot {
    DatabaseSchemaSnapshot {
        metadata: Default::default(),
        enums: Vec::new(),
        relations: vec![SchemaRelation {
            schema: "public".into(),
            name: "users".into(),
            columns: vec![column("id", 1), column("display_name", 2)],
            constraints: None,
            indexes: None,
        }],
    }
}

fn column(name: &str, ordinal: i64) -> SchemaColumn {
    SchemaColumn {
        name: name.to_string(),
        ordinal,
        data_type: "text".to_string(),
        user_type_schema: "pg_catalog".to_string(),
        user_type_name: "text".to_string(),
        nullable: false,
        default: None,
        identity: false,
        identity_generation: None,
        generated: false,
        generation_expression: None,
    }
}

fn projection(
    sql: &str,
) -> Result<Option<Vec<SqlDatabaseProjectionColumn>>, SqlDatabaseValidationError> {
    let statement = crate::checked_statement(sql, 0).expect("parse SQL");
    statement_schema_projection(&statement, &snapshot(), &[])
}

#[test]
fn multi_column_aliases_do_not_invent_projection_types() {
    let statements = sqlparser::parser::Parser::parse_sql(
        &sqlparser::dialect::GenericDialect {},
        "SELECT expand(id) AS (first, second) FROM users",
    )
    .expect("parse multi-column aliases");
    assert_eq!(
        statement_schema_projection(&statements[0], &snapshot(), &[]),
        Ok(None)
    );
    assert_eq!(
        crate::projection::statement_projection_fields(&statements[0]),
        Ok(None)
    );
}

#[test]
fn snapshot_validation_expands_wildcards_and_respects_aliases() {
    assert_eq!(
        projection("SELECT users.* FROM public.users")
            .expect("projection")
            .map(projection_names),
        Some(vec!["id".to_string(), "display_name".to_string()])
    );
    assert_eq!(
        projection("SELECT u.id, u.display_name AS name FROM users AS u")
            .expect("projection")
            .map(projection_names),
        Some(vec!["id".to_string(), "name".to_string()])
    );
}

fn projection_names(columns: Vec<SqlDatabaseProjectionColumn>) -> Vec<String> {
    columns
        .into_iter()
        .map(|column| column.output_name)
        .collect()
}

#[test]
fn snapshot_validation_preserves_source_type_and_nullability_through_aliases() {
    let columns = projection("SELECT display_name AS name FROM users")
        .expect("projection")
        .expect("resolved projection");
    assert_eq!(columns[0].output_name, "name");
    assert_eq!(columns[0].source_column.user_type_name, "text");
    assert!(!columns[0].source_column.nullable);
}

#[test]
fn snapshot_validation_defers_computed_aliases_to_live_describe() {
    assert_eq!(
        projection("SELECT id + 1 AS next_id FROM users").expect("projection"),
        None
    );
}

#[test]
fn snapshot_validation_rejects_unknown_relations_columns_and_qualifiers() {
    assert!(matches!(
        projection("SELECT id FROM accounts"),
        Err(SqlDatabaseValidationError::UnknownRelation(_))
    ));
    assert!(matches!(
        projection("SELECT missing FROM users"),
        Err(SqlDatabaseValidationError::UnknownColumn { .. })
    ));
    assert!(matches!(
        projection("SELECT account.id FROM users"),
        Err(SqlDatabaseValidationError::UnknownQualifier(_))
    ));
}

#[test]
fn snapshot_validation_preserves_quoted_identifier_case() {
    let error = projection("SELECT \"ID\" FROM users").expect_err("case mismatch must fail");
    assert_eq!(
        error.message(),
        "SQL query references unknown column `ID` on relation `public.users`"
    );
}

#[test]
fn report_expressions_validate_every_input_even_after_a_computed_output() {
    for sql in [
        "SELECT sum(missing)::text AS units FROM users",
        "SELECT count(*) AS n, missing FROM users",
        "SELECT id FROM users WHERE id = 1 OR lower(missing) = 'x'",
        "SELECT count(*) AS n FROM users GROUP BY missing",
        "SELECT count(*) AS n FROM users HAVING max(missing) > 0",
        "SELECT count(*) AS n FROM users ORDER BY sum(missing)",
        "SELECT id AS total FROM users ORDER BY total + 1",
        "SELECT id AS total FROM users HAVING total > 1",
        "SELECT id FROM users WHERE EXISTS (SELECT 1) AND missing = 1",
    ] {
        assert!(
            matches!(
                projection(sql),
                Err(SqlDatabaseValidationError::UnknownColumn { .. })
            ),
            "{sql}"
        );
    }
    assert!(matches!(
        projection("SELECT sum(users.id) AS total FROM users u"),
        Err(SqlDatabaseValidationError::UnknownQualifier(_))
    ));
}

#[test]
fn report_expressions_respect_aliases_and_nested_bindings() {
    for sql in [
        r#"SELECT md5(u.display_name) AS "Name", count(*) AS n FROM users u
           WHERE u.id IS NOT NULL GROUP BY "Name" HAVING count(*) > 1 ORDER BY n, "Name""#,
        "SELECT md5(u.id) AS value FROM users u WHERE EXISTS (SELECT other.value FROM other WHERE other.key = u.id)",
        "SELECT row_to_json(u) AS item FROM users u",
        "SELECT sum(octet_length(display_name))::text AS total FROM users ORDER BY 1",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
}

#[test]
fn document_operators_keep_storage_and_missing_values_separate() {
    use ParameterType::{Binary, Bool, Int};
    let mut schema = snapshot();
    for (field, kind) in schema.relations[0]
        .columns
        .iter_mut()
        .zip(["jsonb", "json"])
    {
        field.data_type = kind.into();
        field.user_type_name = kind.into();
    }
    let check = |sql: &str, parameters: &[ParameterType]| {
        let statement = crate::checked_statement(sql, parameters.len()).unwrap();
        statement_schema_projection(&statement, &schema, parameters)
    };
    let fields = check("SELECT id -> $1 AS doc, display_name -> 'item' AS note, id -> $1 ->> $2::integer AS label, id ? $1 AS present, (id -> 'x') ? $1 AS nested, json_typeof(display_name) AS kind, jsonb_array_length(id -> $1) AS length FROM users", &[Binary,Int]).unwrap().unwrap();
    let actual = fields
        .iter()
        .map(|f| {
            (
                f.source_column.user_type_name.as_str(),
                f.source_column.nullable,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        [
            ("jsonb", true),
            ("json", true),
            ("text", true),
            ("bool", false),
            ("bool", true),
            ("text", false),
            ("int4", true)
        ]
    );
    for (sql, params) in [
        ("SELECT id -> $1 AS doc FROM users", vec![Int]),
        ("SELECT display_name ->> $1 AS value FROM users", vec![Bool]),
        ("SELECT id FROM users WHERE id ? $1", vec![Int]),
        ("SELECT id FROM users WHERE id ->> 'x' = $1", vec![Int]),
        (
            "SELECT id FROM users WHERE jsonb_array_length(id -> 'items') >= $1",
            vec![Binary],
        ),
    ] {
        assert!(
            matches!(
                check(sql, &params),
                Err(SqlDatabaseValidationError::InvalidBinding(_))
            ),
            "{sql}"
        );
    }
    assert!(check(
        "SELECT custom.json_typeof(display_name) AS kind FROM users",
        &[]
    )
    .unwrap()
    .is_none());
    assert!(check("SELECT id -> missing AS part FROM users", &[]).is_err());
    schema.relations[0].columns[0].user_type_schema = "custom".into();
    let stmt = crate::checked_statement("SELECT id -> $1 AS item FROM users", 1).unwrap();
    assert_eq!(
        statement_schema_projection(&stmt, &schema, &[Int]),
        Ok(None)
    );
}

#[test]
fn column_counts_and_extrema_preserve_type_and_nullability() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    for (kind, ty) in [
        ("int2", "smallint"),
        ("int4", "integer"),
        ("int8", "bigint"),
        ("text", "text"),
    ] {
        let id = &mut schema.relations[0].columns[0];
        id.user_type_name = kind.into();
        id.data_type = ty.into();
        let sql = "SELECT count(DISTINCT u.display_name) AS names, min(u.id) AS low, pg_catalog.max(u.id) AS high, max(u.display_name) AS last_name, (min(u.id) FILTER (WHERE u.id IS NULL))::text AS filtered FROM users u GROUP BY u.id";
        let stmt = crate::checked_statement(sql, 0).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[])
            .unwrap()
            .unwrap();
        let outputs: Vec<_> = fields
            .iter()
            .map(|field| {
                let column = &field.source_column;
                (
                    column.user_type_name.as_str(),
                    column.data_type.as_str(),
                    column.nullable,
                )
            })
            .collect();
        assert_eq!(
            outputs,
            [
                ("int8", "bigint", false),
                (kind, ty, false),
                (kind, ty, false),
                ("text", "text", true),
                ("text", "text", true),
            ]
        );
    }
    let fields = projection("SELECT count(id) AS n, min(id) AS first_id FROM users")
        .unwrap()
        .unwrap();
    assert!(!fields[0].source_column.nullable);
    assert!(fields[1].source_column.nullable);
    for sql in [
        "SELECT max(id) OVER () AS largest FROM users",
        "SELECT custom.min(id) AS smallest FROM users",
        "SELECT min(md5(id)) AS smallest FROM users",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
}

#[test]
fn stock_report_describes_counts_and_exact_integer_totals() {
    let mut schema = snapshot();
    let quantity = &mut schema.relations[0].columns[0];
    quantity.user_type_name = "int8".into();
    quantity.data_type = "bigint".into();
    let describe = |sql: &str| {
        let statement = crate::checked_statement(sql, 0).expect("report SQL");
        statement_schema_projection(&statement, &schema, &[]).expect("report projection")
    };
    let columns = describe("SELECT display_name, count(*) AS lines, sum(id)::text AS units FROM users GROUP BY display_name ORDER BY sum(id)").unwrap();
    assert_eq!(columns[1].source_column.user_type_name, "int8");
    assert!(!columns[1].source_column.nullable);
    assert_eq!(columns[2].source_column.user_type_name, "text");
    assert!(!columns[2].source_column.nullable);
    for sql in [
        "SELECT sum(id)::text AS total FROM users",
        "SELECT (sum(id) FILTER (WHERE id > 0))::text AS total FROM users GROUP BY display_name",
    ] {
        assert!(describe(sql).unwrap()[0].source_column.nullable, "{sql}");
    }
    assert!(describe("SELECT sum(id) AS total FROM users").is_none());
    assert!(describe("SELECT custom.count(*) AS n FROM users").is_none());
}

#[test]
fn writes_describe_scoped_columns_and_aliases() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    schema.relations[0].columns.reverse();
    for sql in [
        "INSERT INTO users AS u (id) VALUES ('a') RETURNING u.id, display_name AS label",
        "UPDATE public.users u SET display_name = DEFAULT WHERE u.id = 'b' RETURNING id, u.display_name AS label",
        "DELETE FROM users u WHERE u.id = 'c' RETURNING id, display_name AS label",
        "INSERT INTO users DEFAULT VALUES RETURNING *",
        "DELETE FROM users AS u RETURNING u.*",
    ] {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[]).unwrap().unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].output_name, "id");
        assert!(!fields[0].source_column.nullable);
        assert!(fields[1].source_column.nullable);
        assert_eq!(fields[1].source_column.name, "display_name");
        assert_eq!(fields[1].output_name, if sql.ends_with('*') { "display_name" } else { "label" });
    }
}

#[test]
fn writes_validate_bindings_even_without_known_output_types() {
    for sql in [
        "INSERT INTO users (missing) VALUES ('a')",
        "INSERT INTO users (id) VALUES ('a') RETURNING missing",
        "UPDATE users SET missing = 'x'",
        "UPDATE users SET display_name = lower(missing) RETURNING id",
        "UPDATE users SET display_name = 'x' WHERE missing = 'x'",
        "UPDATE users SET display_name = 'x' RETURNING old.missing",
        "DELETE FROM users WHERE missing = 1",
        "DELETE FROM users RETURNING upper(id) AS key, missing",
    ] {
        assert!(
            matches!(projection(sql), Err(SqlDatabaseValidationError::UnknownColumn { column, .. }) if column == "missing"),
            "{sql}"
        );
    }
    assert!(matches!(
        projection("DELETE FROM missing RETURNING id"),
        Err(SqlDatabaseValidationError::UnknownRelation(_))
    ));
    assert!(matches!(
        projection("UPDATE users u SET id = 'x' RETURNING users.id"),
        Err(SqlDatabaseValidationError::UnknownQualifier(_))
    ));
    assert!(matches!(
        projection("INSERT INTO users DEFAULT VALUES RETURNING *, id"),
        Err(SqlDatabaseValidationError::DuplicateOutputName(_))
    ));
}

#[test]
fn writes_leave_unresolved_shapes_to_postgres() {
    for sql in [
        "UPDATE users SET id = 'x'",
        "UPDATE users SET id = t.id FROM other t RETURNING t.id",
        "DELETE FROM users USING other WHERE other.id = users.id RETURNING users.id",
        "INSERT INTO users DEFAULT VALUES RETURNING old.id",
        "UPDATE users SET id = 'x' RETURNING new.*",
        "DELETE FROM users RETURNING ctid",
        "DELETE FROM users RETURNING md5(id) AS label",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
}

#[test]
fn upserts_scope_excluded_to_the_update_action() {
    let insert = "INSERT INTO users AS stored (id, display_name) VALUES ('a', 'b')";
    for action in [
        "DO NOTHING",
        "DO UPDATE SET display_name = DEFAULT",
        "DO UPDATE SET display_name = lower(EXCLUDED.display_name) WHERE stored.id = excluded.id",
    ] {
        let sql = format!("{insert} ON CONFLICT (id) {action} RETURNING stored.id, display_name");
        assert_eq!(
            projection(&sql).unwrap(),
            projection("SELECT id, display_name FROM users").unwrap()
        );
    }
    for clause in [
        "(missing) DO NOTHING",
        "(id) DO UPDATE SET missing = excluded.id",
        "(id) DO UPDATE SET display_name = upper(excluded.missing)",
        "(id) DO UPDATE SET display_name = stored.missing",
        "(id) DO UPDATE SET display_name = DEFAULT WHERE excluded.missing = stored.id",
    ] {
        let sql = format!("{insert} ON CONFLICT {clause}");
        assert!(
            matches!(projection(&sql), Err(SqlDatabaseValidationError::UnknownColumn { column, .. }) if column == "missing"),
            "{sql}"
        );
    }
    for sql in [
        format!("{insert} ON CONFLICT (id) DO NOTHING RETURNING excluded.id"),
        format!("{insert} ON CONFLICT (id) DO UPDATE SET display_name = users.id"),
        format!("{insert} ON CONFLICT (id) DO UPDATE SET display_name = \"EXCLUDED\".id"),
        "UPDATE users SET display_name = excluded.id".into(),
    ] {
        assert!(
            matches!(
                projection(&sql),
                Err(SqlDatabaseValidationError::UnknownQualifier(_))
            ),
            "{sql}"
        );
    }
}

#[test]
fn conflict_targets_use_the_catalog_when_available() {
    let mut schema = snapshot();
    let relation = &mut schema.relations[0];
    relation.constraints = Some(
        [
            ("Names", "u", "UNIQUE (display_name, id)"),
            ("check_id", "c", "CHECK (id <> '')"),
            ("later", "u", "UNIQUE (id) DEFERRABLE INITIALLY DEFERRED"),
            ("overlap", "x", "EXCLUDE USING gist (id WITH =)"),
        ]
        .map(|(name, kind, definition)| SchemaConstraint {
            name: name.into(),
            kind: kind.into(),
            definition: definition.into(),
        })
        .into_iter()
        .collect(),
    );
    relation.indexes = Some(
        [
            (
                "Names",
                "CREATE UNIQUE INDEX \"Names\" ON public.users USING btree (display_name, id)",
            ),
            (
                "later",
                "CREATE UNIQUE INDEX later ON public.users USING btree (id)",
            ),
            (
                "by_name",
                "CREATE INDEX by_name ON public.users USING btree (display_name)",
            ),
        ]
        .map(|(name, definition)| SchemaIndex {
            name: name.into(),
            definition: definition.into(),
        })
        .into_iter()
        .collect(),
    );
    let check = |target: &str| {
        let sql = format!("INSERT INTO users (id) VALUES ('a') ON CONFLICT {target} RETURNING id");
        let stmt = crate::checked_statement(&sql, 0).unwrap();
        statement_schema_projection(&stmt, &schema, &[])
    };
    for target in [
        "DO NOTHING",
        "(id, display_name) DO NOTHING",
        "ON CONSTRAINT \"Names\" DO UPDATE SET id = excluded.id",
        "ON CONSTRAINT overlap DO NOTHING",
    ] {
        assert!(check(target).unwrap().is_some(), "{target}");
    }
    for target in [
        "(display_name) DO NOTHING",
        "(id) DO NOTHING",
        "ON CONSTRAINT names DO NOTHING",
        "ON CONSTRAINT check_id DO NOTHING",
        "ON CONSTRAINT later DO NOTHING",
        "ON CONSTRAINT overlap DO UPDATE SET id = excluded.id",
        "DO UPDATE SET id = excluded.id",
    ] {
        assert!(
            matches!(
                check(target),
                Err(SqlDatabaseValidationError::InvalidConflictTarget { .. })
            ),
            "{target}"
        );
    }
}

#[test]
fn included_columns_are_not_keys_and_unresolved_catalogs_defer() {
    let mut schema = snapshot();
    let stmt = crate::checked_statement("INSERT INTO users (id) VALUES ('a') ON CONFLICT (id, display_name) DO NOTHING RETURNING id", 0).unwrap();
    let check = |schema: &DatabaseSchemaSnapshot| statement_schema_projection(&stmt, schema, &[]);
    assert!(check(&schema).unwrap().is_some());
    schema.relations[0].indexes = Some(vec![SchemaIndex {
        name: "by_id".into(),
        definition: "CREATE UNIQUE INDEX by_id ON users (id) INCLUDE (display_name)".into(),
    }]);
    assert!(matches!(
        check(&schema),
        Err(SqlDatabaseValidationError::InvalidConflictTarget { .. })
    ));
    schema.relations[0].indexes.as_mut().unwrap()[0].definition = "unsupported index syntax".into();
    assert!(check(&schema).unwrap().is_some());
}

#[test]
fn bound_writes_follow_target_order_and_each_slot() {
    use ParameterType::{Binary, Bool, Int};
    let mut schema = snapshot();
    let relation = &mut schema.relations[0];
    relation.columns[0].user_type_name = "int8".into();
    relation.columns[0].data_type = "bigint".into();
    let mut active = column("active", 3);
    active.user_type_name = "bool".into();
    active.data_type = "boolean".into();
    relation.columns.push(active);
    relation.columns.reverse();
    let check = |sql: &str, parameters: &[ParameterType]| {
        let stmt = crate::checked_statement(sql, parameters.len()).unwrap();
        statement_schema_projection(&stmt, &schema, parameters).map_err(|e| e.message())
    };
    for (sql, types) in [
        (
            "INSERT INTO users VALUES ($2,$1,$3)",
            vec![Binary, Int, Bool],
        ),
        ("INSERT INTO users VALUES ($1)", vec![Int]),
        (
            "INSERT INTO users (display_name, id) VALUES ($2,$1),($2,$1)",
            vec![Int, Binary],
        ),
        (
            "UPDATE users SET active = ($1), display_name = $2",
            vec![Bool, Binary],
        ),
        ("UPDATE users SET id = $1::bigint", vec![Binary]),
        (
            "INSERT INTO users (id) VALUES ($1) ON CONFLICT (id) DO UPDATE SET active = $2",
            vec![Int, Bool],
        ),
    ] {
        check(sql, &types).unwrap();
    }
    for (sql, types, expected) in [
        (
            "INSERT INTO users VALUES (1),(2,'name')",
            vec![],
            "row 2 has width 2",
        ),
        (
            "INSERT INTO users VALUES ($1,$2,$3)",
            vec![Int, Binary, Int],
            "$3 has type Int for column `active`",
        ),
        (
            "INSERT INTO users (id) VALUES ($1),(($2))",
            vec![Int, Bool],
            "$2 has type Bool for column `id`",
        ),
        (
            "INSERT INTO users (id,display_name) VALUES ($1,$1)",
            vec![Int],
            "$1 has type Int for column `display_name`",
        ),
        ("UPDATE users SET id = $1", vec![Binary], "expected Int"),
        (
            "INSERT INTO users (id) VALUES ($1) ON CONFLICT (id) DO UPDATE SET active = $2",
            vec![Int, Binary],
            "expected Bool",
        ),
        (
            "INSERT INTO users (id) VALUES (1),(2,3)",
            vec![],
            "row 2 has width 2",
        ),
        (
            "INSERT INTO users (id,display_name) VALUES (1)",
            vec![],
            "row 1 has width 1",
        ),
    ] {
        let error = check(sql, &types).unwrap_err();
        assert!(error.contains(expected), "{sql}: {error}");
    }
}

#[test]
fn predicate_bindings_observe_aliases_and_nested_query_scopes() {
    use ParameterType::{Binary, Bool, Int};
    let mut schema = snapshot();
    let id = &mut schema.relations[0].columns[0];
    id.user_type_name = "int8".into();
    id.data_type = "bigint".into();
    let check = |sql: &str, parameters: &[ParameterType]| {
        let stmt = crate::checked_statement(sql, parameters.len()).unwrap();
        statement_schema_projection(&stmt, &schema, parameters).map_err(|e| e.message())
    };
    for (sql, types) in [
        (
            "SELECT id FROM users u WHERE u.id BETWEEN $1 AND ($2) AND u.display_name IN ($3, $4)",
            vec![Int, Int, Binary, Binary],
        ),
        ("SELECT id FROM users WHERE id = $1::bigint", vec![Binary]),
        (
            "SELECT id FROM users WHERE EXISTS (SELECT id FROM other WHERE id = $1)",
            vec![Bool],
        ),
        ("SELECT id FROM users WHERE id + 1 > $1", vec![Int]),
        (
            "SELECT id FROM users GROUP BY id HAVING ($1) <= id",
            vec![Int],
        ),
        (
            "UPDATE users SET display_name = $1 WHERE $2 IS NOT DISTINCT FROM id",
            vec![Binary, Int],
        ),
        (
            "DELETE FROM users WHERE display_name NOT IN ($1,$2)",
            vec![Binary, Binary],
        ),
    ] {
        check(sql, &types).unwrap();
    }
    for (sql, types, expected) in [
        ("SELECT id FROM users u WHERE $1 < (u.id)",vec![Binary],"$1 has type Binary for column `id`"),
        ("SELECT id FROM users WHERE id >= $1 AND (display_name = $2 OR id < $3)",vec![Int,Int,Int],"$2 has type Int for column `display_name`"),
        ("SELECT id FROM users WHERE id NOT BETWEEN $1 AND ($2)",vec![Int,Bool],"$2 has type Bool for column `id`"),
        ("SELECT id FROM users GROUP BY id HAVING id <> $1",vec![Bool],"expected Int"),
        ("UPDATE users u SET display_name = $1 WHERE u.id IS DISTINCT FROM $1",vec![Binary],"expected Int"),
        ("DELETE FROM users WHERE id IN (1,$1,$2)",vec![Int,Binary],"$2 has type Binary for column `id`"),
        ("INSERT INTO users (id) VALUES ($1) ON CONFLICT (id) DO UPDATE SET display_name = DEFAULT WHERE excluded.id = $2", vec![Int,Bool],"expected Int"),
    ] {
        let error = check(sql,&types).unwrap_err();
        assert!(error.contains(expected), "{sql}: {error}");
    }
}

#[test]
fn branch_shapes_preserve_types_nullability_and_ordinals() {
    let mut schema = snapshot();
    let cols = &mut schema.relations[0].columns;
    cols[0].user_type_name = "int8".into();
    cols[0].data_type = "bigint".into();
    cols[1].nullable = true;
    for (sql, expected) in [
        ("SELECT COALESCE(u.display_name, 'guest') AS label, CASE WHEN id > 0 THEN id ELSE 0 END AS units, CASE id WHEN 1 THEN TRUE END AS enabled FROM users u",
        vec![("text",false), ("int8",false), ("bool",true)]),
        ("SELECT max(COALESCE(display_name, 'guest')) AS label, count(DISTINCT CASE WHEN id > 0 THEN display_name END) AS names, sum(CASE WHEN id > 0 THEN id END)::text AS total FROM users GROUP BY id",
        vec![("text",false),("int8",false),("text",true)]),
        ("SELECT CASE WHEN id > 0 THEN COALESCE(display_name, 'guest') ELSE display_name END AS label, COALESCE(NULL, display_name) AS missing FROM users",
        vec![("text",true),("text",true)]),
        ("UPDATE users SET id = 1 RETURNING COALESCE(display_name, 'guest') AS label, CASE WHEN id = 1 THEN id END AS changed",
        vec![("text",false),("int8",true)]),
        ("SELECT COALESCE(NULL, NULL) AS absent, CASE WHEN id = 0 THEN 1 ELSE 2147483648 END AS n FROM users",
        vec![("text",true),("int8",false)]),
    ] {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[]).unwrap().unwrap();
        assert_eq!(fields.len(), expected.len());
        for (index, (field, (kind, nullable))) in fields.iter().zip(expected).enumerate() {
            let column = &field.source_column;
            assert_eq!(column.user_type_name, kind, "{sql}");
            assert_eq!(column.ordinal, (index + 1) as i64);
            assert_eq!(column.nullable, nullable, "{sql}");
        }
    }
}

#[test]
fn unresolved_branches_still_validate_every_reference() {
    for sql in [
        "SELECT coalesce(id, md5(display_name)) AS label FROM users",
        "SELECT CASE WHEN id IS NULL THEN id ELSE 0 END AS n FROM users",
        "SELECT custom.coalesce(id, display_name) AS label FROM users",
        "SELECT \"coalesce\"(id, display_name) AS label FROM users",
        "SELECT coalesce(id, (SELECT display_name FROM users)) AS label FROM users",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
    for sql in [
        "SELECT coalesce(id, missing) AS label FROM users",
        "SELECT CASE WHEN missing IS NULL THEN id ELSE display_name END AS label FROM users",
        "UPDATE users SET id = 'x' RETURNING CASE WHEN id IS NULL THEN lower(id) ELSE missing END AS label",
    ] {
        assert!(matches!(projection(sql), Err(SqlDatabaseValidationError::UnknownColumn {..})), "{sql}");
    }
}

#[test]
fn conditional_parameters_follow_known_siblings_and_preserve_nulls() {
    use ParameterType::{Binary, Bool, Int};
    let mut schema = snapshot();
    let cols = &mut schema.relations[0].columns;
    cols[0].user_type_name = "int8".into();
    cols[0].data_type = "bigint".into();
    cols[1].nullable = true;
    let check = |sql: &str, params: &[ParameterType]| {
        let statement = crate::checked_statement(sql, params.len()).unwrap();
        statement_schema_projection(&statement, &schema, params).map_err(|e| e.message())
    };
    let sql = "SELECT coalesce(display_name, ($3)) AS label, CASE WHEN $2 THEN $1 ELSE u.id END AS units, CASE id WHEN $1 THEN display_name ELSE $3 END AS alternate FROM users u";
    let fields = check(sql, &[Int, Bool, Binary]).unwrap().unwrap();
    let types: Vec<_> = fields
        .iter()
        .map(|f| {
            (
                f.source_column.user_type_name.as_str(),
                f.source_column.nullable,
            )
        })
        .collect();
    assert_eq!(types, [("text", false), ("int8", false), ("text", true)]);
    for (sql, params, expected) in [
        (
            sql,
            vec![Bool, Bool, Binary],
            "$1 has type Bool for conditional result (int8), expected Int",
        ),
        (
            sql,
            vec![Int, Int, Binary],
            "$2 has type Int for CASE condition, expected Bool",
        ),
        (
            sql,
            vec![Int, Bool, Int],
            "$3 has type Int for conditional result (text), expected Binary",
        ),
        (
            "SELECT CASE id WHEN $1 THEN id END AS n FROM users",
            vec![Binary],
            "$1 has type Binary for column `id`",
        ),
        (
            "SELECT lower(display_name), coalesce($1,id) AS x FROM users",
            vec![Bool],
            "expected Int",
        ),
        (
            "SELECT id FROM users WHERE coalesce(display_name,$1) = 'x'",
            vec![Int],
            "expected Binary",
        ),
        (
            "SELECT min(CASE WHEN id>0 THEN coalesce($1, id) ELSE $2 END) AS x FROM users",
            vec![Int, Binary],
            "$2 has type Binary",
        ),
        (
            "UPDATE users SET id=0 RETURNING COALESCE(display_name,$1) AS x",
            vec![Bool],
            "expected Binary",
        ),
        (
            "DELETE FROM users RETURNING CASE WHEN id=1 THEN $1 ELSE false END AS removed",
            vec![Int],
            "expected Bool",
        ),
    ] {
        let message = check(sql, &params).unwrap_err();
        assert!(message.contains(expected), "{sql}: {message}");
    }
    for sql in [
        "SELECT coalesce(NULL, $1) AS x FROM users",
        "SELECT CASE WHEN id=1 THEN $1 END AS x FROM users",
        "SELECT coalesce(id,$1::bigint) AS x FROM users",
        "SELECT custom.coalesce(id,$1) AS x FROM users",
        "SELECT (SELECT coalesce(id,$1) FROM other) AS x FROM users",
    ] {
        assert_eq!(check(sql, &[Binary]), Ok(None), "{sql}");
    }
}

#[test]
fn integer_calculations_follow_postgres_width_and_nullability() {
    use ParameterType::Int;
    let mut schema = snapshot();
    let columns = &mut schema.relations[0].columns;
    columns[0].user_type_name = "int2".into();
    columns[0].data_type = "smallint".into();
    columns[1].user_type_name = "int8".into();
    columns[1].data_type = "bigint".into();
    columns[1].nullable = true;
    for (sql, types) in [
        ("SELECT u.id + $1 AS small, 1 * id AS promoted, 1 - display_name AS delta, (id + 1) % display_name AS rem FROM users u",
        vec![("int2",false), ("int4",false), ("int8",true), ("int8",true)]),
        ("SELECT (COALESCE(display_name, 0) - $1) * 2 AS adjusted, CASE WHEN id > 0 THEN id / 2 END AS ratio, id + NULL AS missing FROM users",
        vec![("int8",false), ("int4",true), ("int2",true)]),
        ("SELECT max(id + $1) AS high, sum(id * 2) AS units, sum(display_name + id)::text AS total, count(DISTINCT id + 1) AS n FROM users GROUP BY id",
        vec![("int2",false),("int8",false),("text",true),("int8",false)]),
        ("UPDATE users SET id = id + $1 RETURNING (id - 1) AS prior, (display_name * 2)::text AS doubled",
        vec![("int4",false),("text",true)]),
    ] {
        let stmt = crate::checked_statement(sql, 1).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[Int]).unwrap().unwrap();
        let actual: Vec<_> = fields.iter().map(|f| (f.source_column.user_type_name.as_str(), f.source_column.nullable)).collect();
        assert_eq!(actual, types, "{sql}");
    }
}

#[test]
fn arithmetic_checks_slots_including_filters_and_writes() {
    use ParameterType::{Binary, Bool, Int};
    let mut schema = snapshot();
    let col = &mut schema.relations[0].columns[0];
    col.user_type_name = "int8".into();
    col.data_type = "bigint".into();
    let check = |sql: &str, params: &[ParameterType]| {
        let stmt = crate::checked_statement(sql, params.len()).unwrap();
        statement_schema_projection(&stmt, &schema, params).map_err(|e| e.message())
    };
    for (sql, params, reason) in [
        ("SELECT (id - $1) * ($2) AS units FROM users", vec![Int,Binary], "$2 has type Binary for integer arithmetic (int8)"),
        ("SELECT lower(display_name), ($1) + u.id AS n FROM users u", vec![Bool], "expected Int"),
        ("SELECT id FROM users WHERE $1 <= id * 2",vec![Binary],"integer comparison (int8)"),
        ("SELECT max(id + 1) AS n FROM users WHERE (id - $1) BETWEEN 0 AND $2",vec![Int,Bool],"$2 has type Bool"),
        ("UPDATE users AS u SET id = u.id + $1 RETURNING id",vec![Bool],"expected Int"),
        ("DELETE FROM users RETURNING id % $1 AS n",vec![Binary],"expected Int"),
        ("INSERT INTO users (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = excluded.id - $1", vec![Binary], "expected Int"),
        ("SELECT id + missing AS n FROM users", vec![], "unknown column"),
    ] {
        assert!(check(sql,&params).unwrap_err().contains(reason), "{sql}");
    }
    for (sql, params) in [
        ("SELECT id + $1::bigint AS n FROM users", vec![Binary]),
        ("SELECT $1 + $2 AS n FROM users", vec![Binary, Int]),
        (
            "SELECT (SELECT id - $1 FROM others) AS n FROM users",
            vec![Bool],
        ),
        ("SELECT id + 1.5 AS n FROM users", vec![]),
        ("SELECT display_name + $1 AS n FROM users", vec![Binary]),
    ] {
        assert_eq!(check(sql, &params), Ok(None), "{sql}");
    }
}

#[test]
fn predicate_results_distinguish_unknown_from_false() {
    use ParameterType::{Binary, Bool};
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    for (sql, params, nullable) in [
        ("SELECT id = $1 AS same, display_name <> $1 AS different, display_name IS NOT DISTINCT FROM $1 AS matched, display_name IS NULL AS missing FROM users",vec![Binary], vec![false,true,false,false]),
        ("SELECT NOT (display_name LIKE $1) AS hidden, (display_name ILIKE $1) IS TRUE AS visible, id BETWEEN 'a' AND 'z' AS within_range, id IN ('x', NULL) AS listed FROM users",vec![Binary],vec![true,false,false,true]),
        ("SELECT $1 AND id IS NOT NULL AS enabled, $1 OR display_name = 'x' AS maybe, coalesce(display_name = 'x',false) AS known, (display_name = 'x') IS UNKNOWN AS absent FROM users",vec![Bool],vec![false,true,false,false]),
        ("SELECT EXISTS(SELECT 1 FROM other WHERE other.key = users.id) AS present, CASE WHEN id IS NULL THEN id = 'x' END AS flag FROM users",vec![],vec![false,true]),
        ("UPDATE users SET id='y' RETURNING id IS DISTINCT FROM display_name AS changed, display_name IN ('x','y') AS listed",vec![],vec![false,true]),
    ] {
        let stmt = crate::checked_statement(sql,params.len()).unwrap();
        let fields = statement_schema_projection(&stmt,&schema,&params).unwrap().unwrap();
        assert_eq!(fields.len(),nullable.len(),"{sql}");
        for (field, expected) in fields.iter().zip(nullable) {
            assert_eq!(field.source_column.user_type_name,"bool","{sql}");
            assert_eq!(field.source_column.data_type,"boolean","{sql}");
            assert_eq!(field.source_column.nullable,expected,"{sql}");
        }
    }
    assert_eq!(
        projection("SELECT md5(id) = 'a' AS ok FROM users"),
        Ok(None)
    );
}

#[test]
fn boolean_positions_check_only_their_own_slots() {
    use ParameterType::Int;
    for (sql, reason) in [
        ("SELECT id FROM users WHERE ($1)", "Boolean condition"),
        (
            "SELECT id FROM users GROUP BY id HAVING $1",
            "Boolean condition",
        ),
        ("UPDATE users SET id='x' WHERE $1", "Boolean condition"),
        ("DELETE FROM users WHERE NOT $1", "Boolean condition"),
        (
            "SELECT $1 AND id IS NULL AS n FROM users",
            "Boolean condition",
        ),
        (
            "SELECT id FROM users WHERE id IS NULL OR $1",
            "Boolean condition",
        ),
        (
            "SELECT $1 IS NOT FALSE AS n FROM users",
            "Boolean condition",
        ),
        ("SELECT id ILIKE $1 AS matched FROM users", "text pattern"),
        (
            "SELECT id FROM users WHERE coalesce(display_name,id) = $1",
            "comparison (text)",
        ),
        (
            "SELECT id FROM users WHERE (id IS NULL) = $1",
            "comparison (bool)",
        ),
    ] {
        let stmt = crate::checked_statement(sql, 1).unwrap();
        let message = statement_schema_projection(&stmt, &snapshot(), &[Int])
            .unwrap_err()
            .message();
        assert!(message.contains(reason), "{sql}: {message}");
    }
    for sql in [
        "SELECT id IS NULL AS empty FROM users WHERE $1 = 1",
        "SELECT EXISTS(SELECT 1 FROM other WHERE $1) AS flag FROM users",
        "SELECT id FROM users WHERE $1::boolean",
    ] {
        let stmt = crate::checked_statement(sql, 1).unwrap();
        assert!(
            statement_schema_projection(&stmt, &snapshot(), &[Int])
                .unwrap()
                .is_some(),
            "{sql}"
        );
    }
}

#[test]
fn with_writes_resolve_the_target_without_assuming_cte_column_types() {
    let source = "WITH picked AS (SELECT id FROM users LIMIT 1) ";
    let fields = projection(&format!("{source}UPDATE users SET display_name = 'x' WHERE id IN (SELECT id FROM picked) RETURNING display_name AS saved")).unwrap().unwrap();
    assert_eq!(fields[0].output_name, "saved");
    assert_eq!(fields[0].source_column.user_type_name, "text");
    for sql in [
        "INSERT INTO users (missing) SELECT id FROM picked",
        "DELETE FROM users WHERE id IN (SELECT id FROM picked) RETURNING missing",
        "UPDATE users SET missing = 'x'",
    ] {
        assert!(
            matches!(
                projection(&format!("{source}{sql}")),
                Err(SqlDatabaseValidationError::UnknownColumn { .. })
            ),
            "{sql}"
        );
    }
    assert_eq!(
        projection(&format!("{source}SELECT id FROM picked")),
        projection("SELECT id FROM users")
    );
    assert_eq!(
        projection(&format!(
            "{source}UPDATE users SET id = picked.id FROM picked RETURNING picked.id"
        )),
        Ok(None)
    );
}

#[test]
fn text_calculations_preserve_types_nullability_and_scope() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    for (sql, kind, nullable) in [
        ("SELECT lower(u.display_name) AS label, count(*) AS n FROM users u GROUP BY label ORDER BY label", "text", true),
        ("SELECT lower(u.id) AS value FROM users u WHERE EXISTS (SELECT other.value FROM other WHERE other.key = u.id)", "text", false),
        ("SELECT pg_catalog.upper(trim(display_name)) AS label FROM users", "text", true),
        ("SELECT btrim(coalesce(display_name,id)) AS label FROM users", "text", false),
        ("SELECT char_length(lower(display_name)) AS letters FROM users", "int4", true),
        ("SELECT ascii(left(id, 1)) AS initial FROM users", "int4", false),
        ("SELECT pg_catalog.starts_with(id, display_name) AS matched FROM users", "bool", true),
        ("SELECT strpos(reverse(display_name), id) AS pos FROM users", "int4", true),
        ("SELECT right(id, NULL) AS suffix FROM users", "text", true),
        ("UPDATE users SET id = 'x' RETURNING repeat(id, 2) AS label", "text", false),
        ("SELECT textcat(id, display_name) AS label FROM users", "text", true),
        ("SELECT character_length(upper(id)) + 1 AS letters FROM users", "int4", false),
        ("SELECT sum(length(display_name))::text AS total FROM users", "text", true),
        ("SELECT min(lower(id)) AS smallest FROM users", "text", true),
        ("SELECT coalesce(id, lower(display_name)) AS label FROM users", "text", false),
        ("SELECT lower(id) = 'a' AS ok FROM users", "bool", false),
        ("DELETE FROM users RETURNING upper(id) AS label", "text", false),
        ("UPDATE users SET id = 'x' RETURNING length(display_name) AS letters", "int4", true),
    ] {
        let stmt = crate::checked_statement(sql,0).unwrap();
        let fields = statement_schema_projection(&stmt,&schema,&[]).unwrap()
            .unwrap_or_else(|| panic!("missing projection for {sql}"));
        let field = &fields[0].source_column;
        assert_eq!((field.user_type_name.as_str(),field.nullable),(kind,nullable),"{sql}");
    }
    for sql in [
        "SELECT custom.lower(id) AS label FROM users",
        "SELECT custom.left(id, 1) AS label FROM users",
        "SELECT left(id, 2147483648) AS label FROM users",
        "SELECT strpos(id) AS pos FROM users",
        "SELECT \"LOWER\"(id) AS label FROM users",
        "SELECT btrim(id, 'x') AS label FROM users",
        "SELECT lower(id) OVER () AS label FROM users",
        "SELECT lower((SELECT display_name FROM users)) AS label FROM users",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
    schema.relations[0].columns[1].user_type_name = "int4range".into();
    let stmt =
        crate::checked_statement("SELECT lower(display_name) AS bound FROM users", 0).unwrap();
    assert_eq!(statement_schema_projection(&stmt, &schema, &[]), Ok(None));
}

#[test]
fn text_function_parameters_are_checked_independently_of_results() {
    use ParameterType::{Binary, Int};
    let check = |sql: &str, params: &[ParameterType]| {
        let stmt = crate::checked_statement(sql, params.len()).unwrap();
        statement_schema_projection(&stmt, &snapshot(), params).map_err(|e| e.message())
    };
    let sql =
        "SELECT lower(btrim($1)) AS label FROM users WHERE length(id) > $2 AND upper(id) = $3";
    let fields = check(sql, &[Binary, Int, Binary]).unwrap().unwrap();
    assert!(!fields[0].source_column.nullable);
    for (params, reason) in [
        (
            [Int, Int, Binary],
            "text function argument, expected Binary",
        ),
        (
            [Binary, Binary, Binary],
            "integer comparison (int4), expected Int",
        ),
        ([Binary, Int, Int], "comparison (text), expected Binary"),
    ] {
        assert!(check(sql, &params).unwrap_err().contains(reason));
    }
    assert!(check(
        "SELECT reverse(id) AS label FROM users WHERE lower($1) = id",
        &[Int]
    )
    .is_err());
    assert!(check("SELECT custom.lower($1) AS label FROM users", &[Int]).is_ok());
    let prefix = "SELECT left($1, $2) AS prefix FROM users";
    assert!(check(prefix, &[Binary, Int]).unwrap().is_some());
    assert!(check(prefix, &[Binary, Binary])
        .unwrap_err()
        .contains("expected Int"));
    assert!(check("SELECT starts_with($1, id) AS ok FROM users", &[Int])
        .unwrap_err()
        .contains("expected Binary"));
    assert!(check("SELECT strpos(id, $1) AS pos FROM users", &[Int])
        .unwrap_err()
        .contains("expected Binary"));
    assert!(check("SELECT lower($1::text) AS label FROM users", &[Int]).is_ok());
}

#[test]
fn integer_functions_check_width_nulls_and_bound_arguments() {
    use ParameterType::{Binary, Int};
    let mut schema = snapshot();
    let cols = &mut schema.relations[0].columns;
    cols[0].user_type_name = "int8".into();
    cols[0].data_type = "bigint".into();
    cols[1].user_type_name = "int2".into();
    cols[1].data_type = "smallint".into();
    cols[1].nullable = true;
    let check = |sql: &str, params: &[ParameterType]| {
        let stmt = crate::checked_statement(sql, params.len()).unwrap();
        statement_schema_projection(&stmt, &schema, params).map_err(|e| e.message())
    };
    for (sql, params, width, nullable) in [
        (
            "SELECT abs(display_name) AS n FROM users",
            vec![],
            "int2",
            true,
        ),
        (
            "SELECT pg_catalog.gcd(abs(id - 2), $1) AS n FROM users",
            vec![Int],
            "int8",
            false,
        ),
        (
            "DELETE FROM users RETURNING lcm(display_name, id) AS n",
            vec![],
            "int8",
            true,
        ),
    ] {
        let fields = check(sql, &params).unwrap().unwrap();
        let col = &fields[0].source_column;
        assert_eq!(
            (col.user_type_name.as_str(), col.nullable),
            (width, nullable),
            "{sql}"
        );
    }
    for sql in [
        "SELECT id FROM users WHERE gcd(id, $1) > 2",
        "SELECT lcm($1, id) AS n FROM users",
        "UPDATE users SET id = gcd(id, $1) RETURNING id",
    ] {
        let error = check(sql, &[Binary]).unwrap_err();
        assert!(
            error.contains("integer function argument (int8), expected Int"),
            "{error}"
        );
    }
    assert_eq!(
        check("SELECT gcd(display_name, $1) AS n FROM users", &[Int]),
        Ok(None)
    );
    for sql in [
        "SELECT custom.abs(id) AS n FROM users",
        "SELECT gcd(display_name, display_name) AS n FROM users",
        "SELECT gcd(id) AS n FROM users",
        "SELECT abs(id) OVER () AS n FROM users",
        "SELECT gcd(id, true) AS n FROM users",
    ] {
        assert_eq!(check(sql, &[]), Ok(None), "{sql}");
    }
}

#[test]
fn text_slices_and_replacements_check_each_slot() {
    use ParameterType::{Binary, Int};
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    let check = |sql: &str, params: &[ParameterType]| {
        let stmt =
            crate::checked_statement(sql, params.len()).unwrap_or_else(|e| panic!("{sql} {e}"));
        statement_schema_projection(&stmt, &schema, params).map_err(|e| e.message())
    };
    for (sql, nullable) in [
        ("SELECT substr(id, 2) AS part FROM users", false),
        (
            "SELECT pg_catalog.\"substr\"(id, 2, NULL) AS part FROM users",
            true,
        ),
        (
            "SELECT replace(id, display_name, id) AS part FROM users",
            true,
        ),
        (
            "UPDATE users SET id = 'x' RETURNING pg_catalog.replace(id, id, display_name) AS part",
            true,
        ),
    ] {
        let fields = check(sql, &[])
            .unwrap()
            .unwrap_or_else(|| panic!("missing projection for {sql}"));
        let column = &fields[0].source_column;
        assert_eq!(
            (column.user_type_name.as_str(), column.nullable),
            ("text", nullable),
            "{sql}"
        );
    }
    for sql in [
        "SELECT substr(id, 1, 2147483648) AS part FROM users",
        "SELECT custom.replace(id, id, id) AS part FROM users",
        "SELECT replace(id, id) AS part FROM users",
        "SELECT pg_catalog.\"substr\"(id, 1, 2, 3) AS part FROM users",
    ] {
        assert_eq!(check(sql, &[]), Ok(None), "{sql}");
    }
    for (sql, expected) in [
        (
            "SELECT substr($1, $2, $3) AS part FROM users",
            [Binary, Int, Int],
        ),
        (
            "SELECT replace($1, $2, $3) AS part FROM users",
            [Binary, Binary, Binary],
        ),
    ] {
        assert!(check(sql, &expected).unwrap().is_some());
        for slot in 0..3 {
            let mut wrong = expected.each_ref().map(|kind| match kind {
                Binary => Binary,
                _ => Int,
            });
            let reason = match expected[slot] {
                Binary => {
                    wrong[slot] = Int;
                    "expected Binary"
                }
                _ => {
                    wrong[slot] = Binary;
                    "expected Int"
                }
            };
            assert!(
                check(sql, &wrong).unwrap_err().contains(reason),
                "{sql} slot {slot}"
            );
        }
    }
}

#[test]
fn variadic_calls_distinguish_separator_and_value_nulls() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    for (sql, kind, nullable) in [
        ("SELECT concat(NULL, NULL) AS label FROM users", "text", false),
        ("SELECT pg_catalog.concat_ws(id, display_name, NULL, 7, false) AS label FROM users", "text", false),
        ("SELECT concat_ws(display_name, id, true) AS label FROM users", "text", true),
        ("SELECT length(concat_ws(NULL, id)) AS size FROM users", "int4", true),
        ("SELECT num_nulls(display_name, id, NULL) AS absent FROM users", "int4", false),
        ("UPDATE users SET id = 'x' RETURNING pg_catalog.num_nonnulls(display_name, NULL) AS present", "int4", false),
    ] {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[]).unwrap()
            .unwrap_or_else(|| panic!("missing projection for {sql}"));
        let field = &fields[0].source_column;
        assert_eq!((field.user_type_name.as_str(), field.nullable), (kind, nullable), "{sql}");
    }
    for sql in [
        "SELECT concat() AS label FROM users",
        "SELECT concat_ws(id) AS label FROM users",
        "SELECT concat_ws(2, id) AS label FROM users",
        "SELECT num_nonnulls() AS n FROM users",
        "SELECT custom.num_nulls(id) AS n FROM users",
        "SELECT concat(id) OVER () AS label FROM users",
    ] {
        assert_eq!(projection(sql), Ok(None), "{sql}");
    }
    assert!(
        projection("SELECT concat(id, 1, true, missing) AS label FROM users")
            .unwrap_err()
            .message()
            .contains("unknown column `missing`")
    );
}

#[test]
fn variadic_bindings_preserve_nested_type_checks() {
    use ParameterType::{Binary, Int};
    let sql = "SELECT concat_ws(($1), id, left(id, $2), $3::bigint) AS label FROM users";
    let stmt = crate::checked_statement(sql, 3).unwrap();
    let check = |params: &[ParameterType]| {
        statement_schema_projection(&stmt, &snapshot(), params).map_err(|e| e.message())
    };
    let fields = check(&[Binary, Int, Int]).unwrap().unwrap();
    assert!(!fields[0].source_column.nullable);
    assert!(check(&[Int, Int, Int])
        .unwrap_err()
        .contains("expected Binary"));
    assert!(check(&[Binary, Binary, Int])
        .unwrap_err()
        .contains("expected Int"));
}

#[test]
fn joins_preserve_each_alias_and_extend_only_the_missing_side() {
    for (join, left, right) in [
        ("JOIN", false, false),
        ("INNER JOIN", false, false),
        ("LEFT JOIN", false, true),
        ("LEFT OUTER JOIN", false, true),
        ("RIGHT JOIN", true, false),
        ("FULL OUTER JOIN", true, true),
    ] {
        let sql = format!("SELECT a.id, b.id AS other, upper(b.display_name) AS label, coalesce(b.id, a.id) AS fallback FROM users a {join} users b ON a.id = b.id ORDER BY label");
        let fields = projection(&sql).unwrap().unwrap();
        assert_eq!(
            fields
                .iter()
                .map(|f| f.source_column.nullable)
                .collect::<Vec<_>>(),
            [left, right, right, left && right],
            "{join}"
        );
    }
    let sql = "SELECT a.id AS first, b.* FROM users a LEFT JOIN users b ON a.id = b.id";
    let fields = projection(sql).unwrap().unwrap();
    assert!(fields[1..].iter().all(|f| f.source_column.nullable));
    assert_eq!(projection_names(fields), ["first", "id", "display_name"]);
    let sql = "SELECT a.id, b.id AS second, c.id AS third FROM users a JOIN users b ON a.id = b.id RIGHT JOIN users c ON b.id = c.id";
    let fields = projection(sql).unwrap().unwrap();
    assert!(fields[0].source_column.nullable && fields[1].source_column.nullable);
    assert!(!fields[2].source_column.nullable);
    assert!(projection("SELECT a.id FROM users a CROSS JOIN users b")
        .unwrap()
        .is_some());
}

#[test]
fn joins_check_visibility_and_bindings_before_projecting() {
    assert!(
        projection("SELECT a.id FROM users a JOIN users b ON true ORDER BY id")
            .unwrap()
            .is_some()
    );
    assert!(
        projection("SELECT public.users.id FROM public.users JOIN users b ON true")
            .unwrap()
            .is_some()
    );
    for (sql, reason) in [
        (
            "SELECT id FROM users a JOIN users b ON a.id = b.id",
            "ambiguous",
        ),
        (
            "SELECT a.id FROM users a JOIN users b ON true GROUP BY id",
            "ambiguous",
        ),
        (
            "SELECT a.id FROM users a JOIN users b ON id = b.id",
            "ambiguous",
        ),
        (
            "SELECT a.id FROM users a JOIN users b ON c.id = b.id JOIN users c ON c.id = a.id",
            "unknown relation qualifier `c`",
        ),
        (
            "SELECT users.id FROM users a JOIN users b ON true",
            "unknown relation qualifier `users`",
        ),
        (
            "SELECT a.id FROM users a JOIN users a ON true",
            "occurs more than once",
        ),
        (
            "SELECT a.id, b.id FROM users a JOIN users b ON true",
            "duplicate output name",
        ),
        (
            "SELECT a.id FROM users a JOIN missing b ON true",
            "unknown relation",
        ),
        (
            "SELECT custom.f(a.id) AS v FROM users a JOIN users b ON b.missing = a.id",
            "unknown column `missing`",
        ),
        (
            "SELECT a.id FROM users a JOIN users b ON true WHERE b.missing = 'a'",
            "unknown column `missing`",
        ),
    ] {
        assert!(
            projection(sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
    use ParameterType::{Binary, Int};
    let sql = "SELECT a.id FROM users a LEFT JOIN users b ON a.id = b.id AND b.display_name = $1 WHERE length(a.id) > $2";
    let stmt = crate::checked_statement(sql, 2).unwrap();
    let check = |params: &[ParameterType]| {
        statement_schema_projection(&stmt, &snapshot(), params).map_err(|e| e.message())
    };
    assert!(check(&[Binary, Int]).unwrap().is_some());
    assert!(check(&[Int, Int]).unwrap_err().contains("expected Binary"));
    assert!(check(&[Binary, Binary])
        .unwrap_err()
        .contains("expected Int"));
    assert_eq!(
        projection("SELECT a.id FROM users a JOIN LATERAL (SELECT id FROM users) b ON b.id = a.id"),
        projection("SELECT id FROM users")
    );
}

#[test]
fn joined_aggregates_keep_input_types_and_leave_snapshot_unchanged() {
    let mut schema = snapshot();
    let mut amount = column("amount", 2);
    amount.user_type_name = "int4".into();
    amount.data_type = "integer".into();
    schema.relations.push(SchemaRelation {
        schema: "public".into(),
        name: "orders".into(),
        columns: vec![column("owner", 1), amount],
        constraints: None,
        indexes: None,
    });
    let check = |sql: &str| {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        statement_schema_projection(&stmt, &schema, &[])
            .unwrap()
            .unwrap()
    };
    let fields = check("SELECT u.id, count(o.owner) AS n, sum(amount) AS total FROM users u LEFT JOIN orders o ON u.id = o.owner GROUP BY u.id ORDER BY total");
    assert_eq!(fields[1].source_column.user_type_name, "int8");
    assert!(!fields[1].source_column.nullable);
    assert_eq!(fields[2].source_column.user_type_name, "int8");
    assert!(fields[2].source_column.nullable);
    let joined = check("SELECT * FROM users u LEFT JOIN orders o ON u.id = o.owner");
    assert!(joined[3].source_column.nullable);
    assert_eq!(
        projection_names(joined),
        ["id", "display_name", "owner", "amount"]
    );
    assert!(!check("SELECT amount FROM orders")[0].source_column.nullable);
}

#[test]
fn merged_keys_follow_postgres_order_and_integer_width() {
    let mut schema = snapshot();
    let mut small = column("id", 3);
    small.user_type_name = "int4".into();
    small.data_type = "integer".into();
    let mut large = column("id", 1);
    large.user_type_name = "int8".into();
    large.data_type = "bigint".into();
    schema.relations[0].columns = vec![small, column("title", 1), column("scope", 2)];
    schema.relations.push(SchemaRelation {
        schema: "public".into(),
        name: "orders".into(),
        columns: vec![column("scope", 3), large, column("label", 2)],
        constraints: None,
        indexes: None,
    });
    let check = |sql: &str| {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        statement_schema_projection(&stmt, &schema, &[])
            .unwrap()
            .unwrap()
    };
    let fields = check("SELECT * FROM users u FULL JOIN orders o USING (id, scope)");
    assert_eq!(fields[0].source_column.user_type_name, "int8");
    assert_eq!(
        fields
            .iter()
            .map(|f| f.source_column.nullable)
            .collect::<Vec<_>>(),
        [false, false, true, true]
    );
    assert_eq!(projection_names(fields), ["id", "scope", "title", "label"]);
    let fields = check("SELECT * FROM users NATURAL JOIN orders");
    assert_eq!(projection_names(fields), ["scope", "id", "title", "label"]);
    let fields = check("SELECT u.*, o.label FROM users u RIGHT JOIN orders o USING (id)");
    assert_eq!(fields[2].source_column.user_type_name, "int4");
    assert!(fields[2].source_column.nullable);
    assert_eq!(projection_names(fields), ["title", "scope", "id", "label"]);
}

#[test]
fn merged_key_and_qualified_keys_have_independent_nullability() {
    let mut schema = snapshot();
    schema.relations[0].columns[0].nullable = true;
    for (join, merged, right) in [
        ("JOIN", false, false),
        ("LEFT JOIN", true, true),
        ("RIGHT JOIN", true, false),
        ("FULL JOIN", true, true),
    ] {
        let sql = format!(
            "SELECT id, a.id AS lhs, b.display_name AS rhs FROM users a {join} users b USING(id)"
        );
        let stmt = crate::checked_statement(&sql, 0).unwrap();
        let fields = statement_schema_projection(&stmt, &schema, &[])
            .unwrap()
            .unwrap();
        assert_eq!(
            fields
                .iter()
                .map(|f| f.source_column.nullable)
                .collect::<Vec<_>>(),
            [merged, true, right],
            "{sql}"
        );
    }
    let fields =
        projection("SELECT id, a.id AS lhs, b.id AS rhs FROM users a NATURAL FULL JOIN users b")
            .unwrap()
            .unwrap();
    assert_eq!(
        fields
            .iter()
            .map(|f| f.source_column.nullable)
            .collect::<Vec<_>>(),
        [false, true, true]
    );
}

#[test]
fn using_checks_each_input_and_keeps_remaining_duplicates_ambiguous() {
    for (sql, reason) in [
        (
            "SELECT id FROM users a JOIN users b USING(id,id)",
            "occurs more than once",
        ),
        (
            "SELECT id FROM users a JOIN users b USING(missing)",
            "missing from the left input",
        ),
        (
            "SELECT display_name FROM users a JOIN users b USING(id)",
            "ambiguous",
        ),
        (
            "SELECT id FROM users a JOIN users b ON a.id=b.id JOIN users c USING(id)",
            "ambiguous",
        ),
        (
            "SELECT id FROM users a JOIN users b USING(id) JOIN users c ON c.id=a.id",
            "ambiguous",
        ),
    ] {
        assert!(
            projection(sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
    let fields = projection("SELECT id, upper(id) AS label FROM users a JOIN users b USING(id) LEFT JOIN users c USING(id) WHERE id = 'x' ORDER BY id").unwrap().unwrap();
    assert!(!fields[1].source_column.nullable);
    assert!(projection(
        "SELECT id FROM users a JOIN users b USING(id) JOIN users c ON c.id=a.id WHERE c.id='x'"
    )
    .is_err());
}

#[test]
fn scoped_sources_preserve_projection_order_and_null_extension() {
    let sql="WITH picked(k) AS (SELECT id FROM users), totals AS (SELECT k, count(*) AS n FROM picked GROUP BY k) SELECT a.k, b.n FROM picked a LEFT JOIN (SELECT k,n FROM totals) b ON b.k=a.k";
    let fields = projection(sql).unwrap().unwrap();
    assert!(!fields[0].source_column.nullable);
    assert!(fields[1].source_column.nullable);
    assert_eq!(fields[1].source_column.user_type_name, "int8");
    let fields = projection("SELECT d.* FROM (SELECT display_name, id FROM users) d(label, k)")
        .unwrap()
        .unwrap();
    assert_eq!(fields[0].source_column.ordinal, 1);
    assert_eq!(projection_names(fields), ["label", "k"]);
    for sql in [
"WITH users AS (SELECT id AS k FROM public.users) SELECT k AS id FROM users",
"WITH removed AS (DELETE FROM users RETURNING id AS k) SELECT k AS id FROM removed",
"WITH a AS (SELECT id FROM users) SELECT a.id FROM (WITH a AS (SELECT display_name FROM users) SELECT display_name FROM a) b JOIN a ON a.id=b.display_name",
"SELECT a.id FROM users a JOIN (SELECT id FROM users) b ON b.id = a.id",
]{assert_eq!(projection(sql).unwrap().unwrap()[0].source_column.user_type_name,"text","{sql}");}
}
#[test]
fn scoped_sources_validate_inputs_and_output_names() {
    for (sql, reason) in [
        (
            "WITH t AS (SELECT missing FROM users) SELECT * FROM t",
            "unknown column",
        ),
        (
            "WITH t AS (SELECT id AS k FROM users) SELECT id FROM t",
            "unknown column",
        ),
        (
            "WITH t AS (SELECT id FROM users), t AS (SELECT id FROM users) SELECT * FROM t",
            "more than once",
        ),
        ("SELECT * FROM (SELECT id FROM users) t(a,b)", "2 aliases"),
        (
            "SELECT id FROM (SELECT id FROM users) t WHERE t.missing='x'",
            "unknown column",
        ),
    ] {
        assert!(
            projection(sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
    for sql in [
        "WITH users AS (SELECT custom.f(id) AS x FROM public.users) SELECT id FROM users",
        "WITH RECURSIVE a AS (SELECT custom.f(id) AS x FROM users UNION SELECT x FROM a) SELECT x FROM a",
    ] {
        assert_eq!(projection(sql), Ok(None));
    }
    let stmt=crate::checked_statement("WITH t AS (SELECT id FROM users WHERE id=$1) SELECT k FROM (SELECT length(id) AS k FROM t) d WHERE k>$2",2).unwrap();
    use ParameterType::{Binary, Int};
    let check = |params: &[ParameterType]| {
        statement_schema_projection(&stmt, &snapshot(), params).map_err(|e| e.message())
    };
    assert!(check(&[Binary, Int]).unwrap().is_some());
    assert!(check(&[Int, Int]).unwrap_err().contains("expected Binary"));
    assert!(check(&[Binary, Binary])
        .unwrap_err()
        .contains("expected Int"));
}

#[test]
fn set_results_follow_left_labels_and_operator_nullability() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    for (op, left, right, nullable) in [
        ("UNION ALL", "id", "display_name", true),
        ("UNION", "id", "id", false),
        ("INTERSECT", "display_name", "id", false),
        ("INTERSECT ALL", "display_name", "display_name", true),
        ("EXCEPT", "id", "display_name", false),
        ("EXCEPT ALL", "display_name", "id", true),
    ] {
        let sql=format!("(SELECT {left} AS k FROM users LIMIT 1) {op} SELECT {right} AS v FROM users ORDER BY k, 1");
        let statement = crate::checked_statement(&sql, 0).unwrap();
        let fields = statement_schema_projection(&statement, &schema, &[])
            .unwrap()
            .unwrap();
        assert_eq!(fields[0].source_column.nullable, nullable, "{sql}");
        assert_eq!(fields[0].output_name, "k");
        assert_eq!(
            crate::projection::statement_projection_fields(&statement)
                .unwrap()
                .unwrap(),
            ["k"]
        );
    }
    let fields=projection("WITH sizes AS (SELECT length(id) AS n FROM users UNION SELECT count(*) AS total FROM users) SELECT n FROM sizes").unwrap().unwrap();
    assert_eq!(fields[0].source_column.user_type_name, "int8");
}

#[test]
fn set_diagnostics_cover_both_inputs_and_outer_ordering() {
    for (sql, reason) in [
        (
            "SELECT * FROM users UNION ALL SELECT id FROM users",
            "equal column counts (left 2, right 1)",
        ),
        (
            "SELECT id FROM users INTERSECT SELECT count(*) AS n FROM users",
            "incompatible types",
        ),
        (
            "SELECT id FROM users EXCEPT SELECT missing FROM users",
            "unknown column",
        ),
        (
            "SELECT id FROM users UNION SELECT display_name FROM users ORDER BY display_name",
            "unknown output",
        ),
        (
            "SELECT id FROM users UNION SELECT id FROM users ORDER BY 2",
            "outside the result",
        ),
        (
            "SELECT id FROM users UNION SELECT id FROM users ORDER BY users.id",
            "output name or position",
        ),
        (
            "SELECT unknown_fn(id) AS x FROM users UNION SELECT missing FROM users",
            "unknown column",
        ),
    ] {
        assert!(
            projection(sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
    assert_eq!(
        projection("SELECT id FROM users UNION SELECT custom.f(id) AS k FROM users"),
        Ok(None)
    );
    let stmt = crate::checked_statement(
        "SELECT id FROM users UNION SELECT id FROM users WHERE id=$1",
        1,
    )
    .unwrap();
    assert!(
        statement_schema_projection(&stmt, &snapshot(), &[ParameterType::Int])
            .unwrap_err()
            .message()
            .contains("expected Binary")
    );
}

#[test]
fn lateral_inputs_are_scoped_before_null_extension() {
    let fields=projection("SELECT a.id, b.* FROM users a LEFT JOIN LATERAL (SELECT * FROM users u WHERE u.id = a.id ORDER BY u.display_name LIMIT 1) b ON true").unwrap_err();
    assert!(matches!(
        fields,
        SqlDatabaseValidationError::DuplicateOutputName(_)
    ));
    let fields=projection("SELECT a.id AS owner, b.* FROM users a LEFT JOIN LATERAL (SELECT * FROM users u WHERE u.id = a.id ORDER BY u.display_name LIMIT 1) b ON true").unwrap().unwrap();
    assert!(!fields[0].source_column.nullable);
    assert!(fields[1].source_column.nullable && fields[2].source_column.nullable);
    assert_eq!(projection_names(fields), ["owner", "id", "display_name"]);
    for sql in [
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT a.id) b",
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT a.*) b",
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT c.id FROM users u CROSS JOIN LATERAL (SELECT a.id FROM users v WHERE u.id=v.id) c) b",
"SELECT b.id FROM users a JOIN users z USING(id) CROSS JOIN LATERAL (SELECT id) b",
"SELECT b.id FROM users a CROSS JOIN LATERAL (WITH t AS (SELECT a.id) SELECT id FROM t) b",
] {assert_eq!(projection(sql).unwrap().unwrap()[0].source_column.user_type_name,"text","{sql}");}
    let shadow=projection("SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT a.id FROM (SELECT length(id) AS id FROM users) a) b").unwrap().unwrap();
    assert_eq!(shadow[0].source_column.user_type_name, "int4");
}

#[test]
fn lateral_references_respect_direction_and_shadowing() {
    for sql in [
"SELECT b.id FROM users a JOIN (SELECT a.id FROM users u) b ON true",
        "SELECT b.id FROM users a RIGHT JOIN LATERAL (SELECT a.id) b ON true",
"SELECT b.id FROM users a RIGHT JOIN LATERAL (SELECT a.id FROM users u) b ON true",
"SELECT b.id FROM users a FULL JOIN LATERAL (SELECT a.id FROM users u) b ON true",
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT c.id FROM users u) b JOIN users c ON true",
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT a.id FROM (SELECT display_name FROM users) a) b",
"SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT a.id FROM users u) b WHERE u.id=a.id",
"SELECT b.id FROM users a JOIN users z ON true CROSS JOIN LATERAL (SELECT id) b",
] { assert!(projection(sql).is_err(),"{sql}"); }
    let stmt = crate::checked_statement(
        "SELECT b.id FROM users a CROSS JOIN LATERAL (SELECT u.id FROM users u WHERE a.id=$1) b",
        1,
    )
    .unwrap();
    assert!(
        statement_schema_projection(&stmt, &snapshot(), &[ParameterType::Int])
            .unwrap_err()
            .message()
            .contains("expected Binary")
    );
}

#[test]
fn recursive_ctes_resolve_dependencies_and_working_columns() {
    let inferred = projection("WITH RECURSIVE seq AS (SELECT 1 AS n UNION ALL SELECT n+1 FROM seq WHERE n<10) SELECT n FROM seq").unwrap().unwrap();
    assert_eq!(inferred[0].source_column.user_type_name, "int4");
    for sql in [
"WITH RECURSIVE a AS (SELECT id FROM users) SELECT id FROM a",
"WITH RECURSIVE x AS (SELECT id FROM a), a AS (SELECT id FROM users) SELECT id FROM x",
"WITH RECURSIVE users(k) AS (SELECT id FROM public.users UNION SELECT u.id FROM public.users u JOIN users r ON u.id=r.k) SELECT k AS id FROM users",
"WITH RECURSIVE r(k) AS (SELECT id FROM users UNION ALL SELECT k FROM r WHERE k='x'), labels AS (SELECT k FROM r) SELECT k AS id FROM labels",
] {let fields=projection(sql).unwrap().unwrap(); assert_eq!(fields[0].output_name,"id"); assert_eq!(fields[0].source_column.user_type_name,"text");}
    let seq=projection("WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<10) SELECT n FROM seq").unwrap().unwrap();
    assert_eq!(seq[0].source_column.user_type_name, "int4");
    assert!(!seq[0].source_column.nullable);
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    let stmt=crate::checked_statement("WITH RECURSIVE r(x,y,z) AS (SELECT id, id, id FROM users UNION SELECT u.display_name,r.x,r.y FROM r JOIN users u ON u.id=r.z) SELECT * FROM r",0).unwrap();
    let fields = statement_schema_projection(&stmt, &schema, &[])
        .unwrap()
        .unwrap();
    assert_eq!(fields.len(), 3);
    assert!(fields.iter().all(|f| f.source_column.nullable));
}

#[test]
fn recursive_ctes_validate_the_seed_and_each_step() {
    let nullable = "WITH RECURSIVE r AS (SELECT id FROM users UNION SELECT r.id FROM users LEFT JOIN r ON true) SELECT * FROM r";
    assert!(projection(nullable)
        .unwrap_err()
        .message()
        .contains("nullable side"));
    for (body, reason) in [
        ("SELECT id FROM r", "requires UNION"),
        (
            "SELECT id FROM r UNION SELECT id FROM users",
            "starting query",
        ),
        (
            "SELECT id FROM users UNION SELECT a.id FROM r a JOIN r b ON true",
            "more than once",
        ),
        (
            "SELECT id FROM users UNION SELECT missing FROM r",
            "unknown column",
        ),
        (
            "SELECT missing FROM users UNION SELECT id FROM r",
            "unknown column",
        ),
        (
            "SELECT id FROM users UNION SELECT id, id AS extra FROM r",
            "equal column counts",
        ),
        (
            "SELECT id FROM users UNION SELECT length(id) AS n FROM r",
            "incompatible types",
        ),
        (
            "SELECT length(id) AS id FROM users UNION SELECT 3000000000 AS id FROM r",
            "starts as integer",
        ),
        (
            "SELECT id FROM users UNION SELECT id FROM r LIMIT 5",
            "cannot order or limit",
        ),
    ] {
        let sql = format!("WITH RECURSIVE r AS ({body}) SELECT * FROM r");
        assert!(
            projection(&sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
    assert!(projection(
        "WITH RECURSIVE a AS (SELECT id FROM b), b AS (SELECT id FROM a) SELECT * FROM a"
    )
    .unwrap_err()
    .message()
    .contains("mutually recursive"));
    let stmt=crate::checked_statement("WITH RECURSIVE r(k) AS (SELECT id FROM users WHERE id=$1 UNION SELECT k FROM r WHERE k=$2) SELECT k FROM r",2).unwrap();
    use ParameterType::{Binary, Int};
    for types in [[Binary, Int], [Int, Binary]] {
        assert!(statement_schema_projection(&stmt, &snapshot(), &types)
            .unwrap_err()
            .message()
            .contains("expected Binary"));
    }
}

#[test]
fn recursive_dependencies_follow_nested_with_visibility() {
    for sql in [
        "WITH RECURSIVE a AS (WITH a AS (SELECT id FROM users) SELECT id FROM a) SELECT id FROM a",
        "WITH RECURSIVE a AS (WITH b AS (SELECT id FROM b) SELECT id FROM b), b AS (SELECT id FROM users) SELECT id FROM a",
        "WITH RECURSIVE a AS (WITH first AS (SELECT id FROM b), b AS (SELECT id FROM first) SELECT id FROM b), b AS (SELECT id FROM users) SELECT id FROM a",
        "WITH RECURSIVE a AS (WITH RECURSIVE b AS (SELECT id FROM c), c AS (SELECT id FROM users) SELECT id FROM b), c AS (SELECT id FROM a) SELECT id FROM c",
        "WITH RECURSIVE a AS (WITH seed AS (SELECT id FROM users) SELECT id FROM seed UNION SELECT id FROM a) SELECT id FROM a",
        "WITH RECURSIVE a AS (SELECT id FROM users UNION SELECT a.id FROM a JOIN (WITH a AS (SELECT id FROM users) SELECT id FROM a) q ON a.id=q.id) SELECT id FROM a",
        "WITH RECURSIVE a AS (SELECT id FROM users UNION SELECT a.id FROM a LEFT JOIN (WITH a AS (SELECT id FROM users) SELECT id FROM a) q ON a.id=q.id) SELECT id FROM a",
        "WITH RECURSIVE a AS (WITH users AS (SELECT id FROM public.users) SELECT id FROM users UNION SELECT id FROM a) SELECT display_name AS id FROM users",
    ] {
        let row=projection(sql).unwrap().unwrap();
        assert_eq!(row[0].source_column.user_type_name,"text","{sql}");
        assert!(!row[0].source_column.nullable,"{sql}");
    }
    let sql = "WITH RECURSIVE a AS (WITH b AS (SELECT length(id) AS size FROM users) SELECT size FROM b), b AS (SELECT id FROM users) SELECT a.size, b.id FROM a JOIN b ON true";
    let fields = projection(sql).unwrap().unwrap();
    assert_eq!(fields[0].source_column.user_type_name, "int4");
    assert_eq!(fields[1].source_column.user_type_name, "text");
}

#[test]
fn recursive_dependencies_preserve_inner_and_outer_errors() {
    for (sql,reason) in [
        ("WITH RECURSIVE a AS (WITH a AS (SELECT missing FROM users) SELECT id FROM a) SELECT id FROM a", "unknown column"),
        ("WITH RECURSIVE a AS (WITH a AS (SELECT id AS k FROM users) SELECT id FROM a) SELECT id FROM a", "unknown column"),
        ("WITH RECURSIVE a AS (WITH b AS (SELECT id FROM b) SELECT id FROM b), b AS (SELECT id FROM a) SELECT id FROM a", "mutually recursive"),
        ("WITH RECURSIVE a AS (WITH t AS (SELECT id FROM a) SELECT id FROM t UNION SELECT id FROM users) SELECT id FROM a", "nested WITH definition"),
        ("WITH RECURSIVE a AS (SELECT id FROM users UNION SELECT a.id FROM a JOIN (WITH a AS (SELECT id FROM users) SELECT missing FROM a) q ON true) SELECT id FROM a", "unknown column"),
        ("WITH RECURSIVE a AS (WITH a AS (SELECT id FROM users) SELECT id FROM a) SELECT missing FROM a", "unknown column"),
    ] {
        assert!(projection(sql).unwrap_err().message().contains(reason),"{sql}");
    }
}

#[test]
fn joins_and_sets_apply_catalog_promotions_without_changing_inputs() {
    for (a, b, forward, reverse) in [
        ("int8", "numeric", "numeric", "numeric"),
        ("numeric", "float4", "float4", "float4"),
        ("int4", "float8", "float8", "float8"),
        ("float8", "float4", "float8", "float8"),
        ("varchar", "text", "varchar", "text"),
        ("bpchar", "varchar", "bpchar", "varchar"),
        ("date", "timestamp", "timestamp", "timestamp"),
        ("timestamp", "timestamptz", "timestamptz", "timestamptz"),
        ("timetz", "time", "timetz", "timetz"),
    ] {
        let mut schema = snapshot();
        let fields = &mut schema.relations[0].columns;
        fields[0].user_type_name = a.into();
        fields[1].user_type_name = b.into();
        fields[1].nullable = true;
        for (lhs, rhs, expected) in [
            ("id", "display_name", forward),
            ("display_name", "id", reverse),
        ] {
            let inputs = format!(
                "WITH x AS (SELECT {lhs} AS k FROM users), y AS (SELECT {rhs} AS k FROM users)"
            );
            for (query, nullable) in [
                ("SELECT k FROM x UNION ALL SELECT k FROM y", true),
                ("SELECT k FROM x INTERSECT SELECT k FROM y", false),
                ("SELECT k FROM x FULL JOIN y USING (k)", true),
                ("SELECT k FROM x NATURAL JOIN y", false),
            ] {
                let sql = format!("{inputs} {query}");
                let stmt = crate::checked_statement(&sql, 0).unwrap();
                let result = statement_schema_projection(&stmt, &schema, &[])
                    .unwrap()
                    .unwrap();
                assert_eq!(result[0].source_column.user_type_name, expected, "{sql}");
                assert_eq!(result[0].source_column.nullable, nullable, "{sql}");
            }
        }
        let fields = &schema.relations[0].columns;
        assert_eq!(fields[0].user_type_name, a);
        assert_eq!(fields[1].user_type_name, b);
    }
    let mut domain = column("id", 1);
    domain.user_type_schema = "custom".into();
    assert!(joins::common_type(&domain, &column("id", 1)).is_none());
}

#[test]
fn comma_groups_preserve_order_and_isolate_outer_joins() {
    for join in ["FULL JOIN users c USING (id)", "NATURAL FULL JOIN users c"] {
        let sql = format!(
            "SELECT a.id AS first, b.id AS second, c.id AS third FROM users a, users b {join}"
        );
        let fields = projection(&sql).unwrap().unwrap();
        assert!(!fields[0].source_column.nullable);
        assert!(fields[1].source_column.nullable && fields[2].source_column.nullable);
    }
    let sql="SELECT * FROM (SELECT id AS first FROM users) a, (SELECT display_name AS lhs, id FROM users) b FULL JOIN (SELECT id, display_name AS rhs FROM users) c USING (id), (SELECT id AS last FROM users) d";
    let fields = projection(sql).unwrap().unwrap();
    assert_eq!(
        fields
            .iter()
            .map(|f| f.source_column.nullable)
            .collect::<Vec<_>>(),
        [false, false, true, true, false]
    );
    assert_eq!(
        projection_names(fields),
        ["first", "id", "lhs", "rhs", "last"]
    );
    let sql="SELECT a.id AS first, b.id AS second, c.id AS third FROM users a, users b RIGHT JOIN users c ON b.id=c.id WHERE a.id=c.id";
    let fields = projection(sql).unwrap().unwrap();
    assert_eq!(
        fields
            .iter()
            .map(|f| f.source_column.nullable)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
    let stmt = crate::checked_statement(
        "SELECT a.id FROM users a, users b WHERE a.id=b.id AND b.display_name=$1",
        1,
    )
    .unwrap();
    assert!(
        statement_schema_projection(&stmt, &snapshot(), &[ParameterType::Int])
            .unwrap_err()
            .message()
            .contains("expected Binary")
    );
}

#[test]
fn comma_groups_separate_on_visibility_from_lateral_visibility() {
    for sql in [
        "SELECT b.id FROM users a, LATERAL (SELECT a.id) b",
        "SELECT d.id FROM users a, users b JOIN LATERAL (SELECT a.id) d ON true",
        "SELECT d.id FROM users a, users b RIGHT JOIN LATERAL (SELECT a.id) d ON true",
        "SELECT d.id FROM users a, users b CROSS JOIN LATERAL (SELECT a.id FROM users u WHERE u.id=b.id) d",
        "SELECT d.id FROM users a, LATERAL (SELECT a.id) b, LATERAL (SELECT b.id) d",
    ] {assert_eq!(projection(sql).unwrap().unwrap()[0].source_column.user_type_name,"text","{sql}");}
    for (sql, reason) in [
        (
            "SELECT a.id FROM users a, users b JOIN users c ON c.id=a.id",
            "unknown relation qualifier",
        ),
        ("SELECT a.id FROM users a, users a", "occurs more than once"),
        (
            "SELECT a.id FROM users a, users b JOIN users a ON true",
            "occurs more than once",
        ),
        ("SELECT id FROM users a, users b", "ambiguous"),
        (
            "SELECT d.id FROM users a, users b JOIN LATERAL (SELECT id) d ON true",
            "ambiguous",
        ),
        (
            "SELECT d.id FROM users a, users b RIGHT JOIN LATERAL (SELECT b.id) d ON true",
            "unknown relation qualifier",
        ),
        (
            "SELECT d.id FROM users a, (SELECT a.id FROM users u) d",
            "unknown relation qualifier",
        ),
        (
            "SELECT a.id FROM users a, (SELECT display_name FROM users) b JOIN users c USING (id)",
            "missing from the left input",
        ),
        (
            "SELECT a.id FROM users a, LATERAL (SELECT c.id) b, users c",
            "unknown relation qualifier",
        ),
    ] {
        assert!(
            projection(sql).unwrap_err().message().contains(reason),
            "{sql}"
        );
    }
}

#[test]
fn explicit_domain_and_user_casts_use_package_catalog_evidence() {
    let mut schema = snapshot();
    schema.relations[0].columns[1].nullable = true;
    schema.relations[0].columns[0].user_type_schema = "shop".into();
    schema.relations[0].columns[0].user_type_name = "phase".into();
    schema.metadata=serde_json::from_value(serde_json::json!({
        "domains":[{"namespace":"shop","name":"sku","base_schema":"pg_catalog","base_name":"text","required":true}],
        "casts":[{"source_schema":"shop","source_name":"phase","target_schema":"pg_catalog","target_name":"int8","method":"f"}]
    })).unwrap();
    for sql in [
        "SELECT id::bigint AS units, CAST(display_name AS shop.sku) AS code FROM users",
        "UPDATE users SET display_name='x' RETURNING id::pg_catalog.int8 AS units, display_name::shop.sku AS code",
        "WITH t AS (SELECT id, display_name FROM users) SELECT t.id::bigint AS units, t.display_name::shop.sku AS code FROM t",
    ] {
        let stmt=crate::checked_statement(sql,0).unwrap();
        let fields=statement_schema_projection(&stmt,&schema,&[]).unwrap().unwrap();
        assert_eq!(fields[0].source_column.user_type_name,"int8");
        assert!(fields[0].source_column.nullable);
        assert_eq!(fields[1].source_column.user_type_name,"text");
        assert!(!fields[1].source_column.nullable);
    }
    for sql in [
        "SELECT id::integer AS units FROM users",
        "SELECT display_name::other.sku AS code FROM users",
    ] {
        let stmt = crate::checked_statement(sql, 0).unwrap();
        assert_eq!(
            statement_schema_projection(&stmt, &schema, &[]),
            Ok(None),
            "{sql}"
        );
    }
    let stmt = crate::checked_statement("SELECT id::bigint FROM users", 0).unwrap();
    schema.metadata = Default::default();
    assert_eq!(statement_schema_projection(&stmt, &schema, &[]), Ok(None));
}

#[test]
fn casts_preserve_nulls_and_column_names() {
    let mut schema = snapshot();
    schema.relations[0].columns[0].nullable = true;
    let stmt = crate::checked_statement(
        "SELECT id::bigint, display_name::varchar AS label FROM users",
        0,
    )
    .unwrap();
    let fields = statement_schema_projection(&stmt, &schema, &[])
        .unwrap()
        .unwrap();
    assert!(fields[0].source_column.nullable);
    assert_eq!(fields[0].source_column.user_type_name, "int8");
    assert_eq!(fields[1].source_column.user_type_name, "varchar");
    assert_eq!(projection_names(fields), ["id", "label"]);
}

#[test]
fn enum_output_requires_the_qualified_catalog_type() {
    let mut schema = snapshot();
    schema.enums =
        serde_json::from_str(r#"[{"schema":"public","name":"visibility","labels":["team"]}]"#)
            .unwrap();
    let stmt = crate::checked_statement("SELECT id::text AS label FROM users", 0).unwrap();
    for (namespace, kind, nullable, expected) in [
        ("other", "visibility", false, None),
        ("public", "custom", false, None),
        ("public", "visibility", false, Some(false)),
        ("public", "visibility", true, Some(true)),
    ] {
        let id = &mut schema.relations[0].columns[0];
        id.user_type_schema = namespace.into();
        id.user_type_name = kind.into();
        id.nullable = nullable;
        let result = statement_schema_projection(&stmt, &schema, &[]).unwrap();
        assert_eq!(
            result.map(|fields| {
                assert_eq!(fields[0].source_column.user_type_name, "text");
                fields[0].source_column.nullable
            }),
            expected
        );
    }
}

#[test]
fn timestamp_formatting_can_return_null_for_infinite_values() {
    for nullable in [true, false] {
        let mut schema = snapshot();
        let id = &mut schema.relations[0].columns[0];
        id.user_type_name = "timestamptz".into();
        id.nullable = nullable;
        for (expr, expected) in [
            ("to_char(id, 'YYYY')", Some(true)),
            (
                "coalesce(pg_catalog.to_char(timezone('UTC', id), 'YYYY'), id::text)",
                Some(nullable),
            ),
            ("custom.to_char(id, 'YYYY')", None),
            ("to_char(custom.timezone('UTC', id), 'YYYY')", None),
            ("to_char(timezone(1, id), 'YYYY')", None),
            ("to_char(timezone('UTC', display_name), 'YYYY')", None),
            ("to_char(id, 1)", None),
        ] {
            let sql = format!("SELECT {expr} AS time FROM users");
            let stmt = crate::checked_statement(&sql, 0).unwrap();
            let result = statement_schema_projection(&stmt, &schema, &[]).unwrap();
            assert_eq!(
                result.map(|fields| {
                    assert_eq!(fields[0].source_column.user_type_name, "text");
                    fields[0].source_column.nullable
                }),
                expected,
                "{expr}"
            );
        }
    }
}
