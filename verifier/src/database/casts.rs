//! Direct column casts use the selected package's catalog evidence.
//! A cast function can return NULL even for a non-null input.
use super::{
    joins, postgres_identifier_name as ident, SchemaColumn, Sources,
    SqlDatabaseValidationError as Error,
};
use serde::Deserialize;
use sqlparser::ast::{DataType, Expr};

#[derive(Default, Deserialize)]
pub(super) struct Metadata {
    domains: Vec<Domain>,
    casts: Vec<Cast>,
}

#[derive(Deserialize)]
struct Domain {
    namespace: String,
    name: String,
    base_schema: String,
    base_name: String,
    required: bool,
}

#[derive(Deserialize)]
struct Cast {
    source_schema: String,
    source_name: String,
    target_schema: String,
    target_name: String,
    method: String,
}

fn target(data_type: &DataType) -> Option<(String, String)> {
    use DataType::*;
    let kind = match data_type {
        BigInt(_) | Int8(_) => "int8",
        Integer(_) | Int(_) | Int4(_) => "int4",
        SmallInt(_) | Int2(_) => "int2",
        Boolean | Bool => "bool",
        Text => "text",
        Varchar(_) => "varchar",
        Custom(name, params) if params.is_empty() => {
            return match name.0.as_slice() {
                [schema, kind] => Some((ident(schema.as_ident()?), ident(kind.as_ident()?))),
                [kind] => Some(("public".into(), ident(kind.as_ident()?))),
                _ => None,
            }
        }
        _ => return None,
    };
    Some(("pg_catalog".into(), kind.into()))
}

pub(super) fn describe(
    expr: &Expr,
    sources: Sources<'_>,
    alias: Option<&str>,
    snapshot: &super::DatabaseSchemaSnapshot,
) -> Result<Option<SchemaColumn>, Error> {
    let Expr::Cast {
        expr, data_type, ..
    } = expr
    else {
        return Ok(None);
    };
    let Some((schema, name)) = target(data_type) else {
        return Ok(None);
    };
    let mut input = expr.as_ref();
    while let Expr::Nested(inner) = input {
        input = inner;
    }
    let Some(source) = joins::resolve_column(input, sources, alias)? else {
        return Ok(None);
    };
    let metadata = &snapshot.metadata;
    let domain = metadata
        .domains
        .iter()
        .find(|d| d.namespace == schema && d.name == name);
    let (schema, name) = match domain {
        Some(d) => (&d.base_schema, &d.base_name),
        None => (&schema, &name),
    };
    let cast = metadata.casts.iter().find(|c| {
        c.source_schema == source.user_type_schema
            && c.source_name == source.user_type_name
            && &c.target_schema == schema
            && &c.target_name == name
    });
    let same = &source.user_type_schema == schema && &source.user_type_name == name;
    let builtin = |schema: &str, name: &str| {
        schema == "pg_catalog"
            && matches!(
                name,
                "int2"
                    | "int4"
                    | "int8"
                    | "text"
                    | "bpchar"
                    | "varchar"
                    | "bool"
                    | "numeric"
                    | "float4"
                    | "float8"
            )
    };
    // Enum output to text uses PostgreSQL's I/O coercion without a pg_cast row.
    let enum_text = schema == "pg_catalog"
        && name == "text"
        && snapshot
            .enums
            .iter()
            .any(|e| e.schema == source.user_type_schema && e.name == source.user_type_name);
    if !same
        && !enum_text
        && cast.is_none()
        && !(builtin(schema, name) && builtin(&source.user_type_schema, &source.user_type_name))
    {
        return Ok(None);
    }
    let nullable = (source.nullable || cast.is_some_and(|c| c.method != "b"))
        && !domain.is_some_and(|d| d.required);
    Ok(Some(SchemaColumn {
        name: source.name.clone(),
        ordinal: source.ordinal,
        data_type: if schema == "pg_catalog" {
            match name.as_str() {
                "int2" => "smallint",
                "int4" => "integer",
                "int8" => "bigint",
                "bool" => "boolean",
                "varchar" => "character varying",
                other => other,
            }
            .to_owned()
        } else {
            name.clone()
        },
        user_type_schema: schema.clone(),
        user_type_name: name.clone(),
        nullable,
        default: None,
        identity: false,
        identity_generation: None,
        generated: false,
        generation_expression: None,
    }))
}
