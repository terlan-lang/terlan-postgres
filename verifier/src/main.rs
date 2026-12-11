use sqlparser::ast::{Value, ValueWithSpan, Visit, Visitor};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::process::ExitCode;

struct ParameterSlots {
    count: usize,
    seen: BTreeSet<usize>,
}

impl Visitor for ParameterSlots {
    type Break = String;

    fn pre_visit_value(&mut self, value: &ValueWithSpan) -> ControlFlow<String> {
        let Value::Placeholder(text) = &value.value else {
            return ControlFlow::Continue(());
        };
        let slot = text
            .strip_prefix('$')
            .and_then(|digits| digits.parse::<usize>().ok());
        match slot {
            Some(index) if index > 0 && index <= self.count => {
                self.seen.insert(index);
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break(format!(
                "unexpected placeholder {text} for {} bound parameters",
                self.count
            )),
        }
    }
}

fn verify(sql: &str, parameter_count: usize) -> Result<(), String> {
    let statements =
        Parser::parse_sql(&PostgreSqlDialect {}, sql).map_err(|err| err.to_string())?;
    let [statement] = statements.as_slice() else {
        return Err(format!(
            "expected one PostgreSQL statement, found {}",
            statements.len()
        ));
    };
    let mut slots = ParameterSlots {
        count: parameter_count,
        seen: BTreeSet::new(),
    };
    if let ControlFlow::Break(error) = statement.visit(&mut slots) {
        return Err(error);
    }
    if slots.seen.len() != parameter_count {
        let missing = (1..=parameter_count)
            .find(|index| !slots.seen.contains(index))
            .unwrap();
        return Err(format!(
            "bound parameter ${missing} is missing from the statement"
        ));
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let count = match args.as_slice() {
        [count] => count.parse::<usize>().ok(),
        _ => None,
    };
    let Some(count) = count else {
        eprintln!("usage: terlan-postgres-verify <parameter-count> < bound-query.sql");
        return ExitCode::from(2);
    };
    let mut sql = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut sql) {
        eprintln!("cannot read SQL: {error}");
        return ExitCode::FAILURE;
    }
    match verify(&sql, count) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_postgres_parameter_slots_in_nested_queries() {
        verify("SELECT DISTINCT ON (id) id FROM users WHERE id IN (SELECT $2::int) AND name = $1 OR id = $2", 2).unwrap();
    }

    #[test]
    fn skips_quoted_text_and_comments() {
        verify(
            "SELECT '$2', $tag$ $3; $tag$, \"column$4\", $1 /* $5 */ -- $6",
            1,
        )
        .unwrap();
    }

    #[test]
    fn rejects_absent_and_unbound_slots() {
        assert!(verify("SELECT $2", 2)
            .unwrap_err()
            .contains("$1 is missing"));
        assert!(verify("SELECT $0", 1).is_err());
        assert!(verify("SELECT $2", 1).is_err());
        assert!(verify("SELECT '$1'", 1).is_err());
    }

    #[test]
    fn requires_one_well_formed_statement() {
        for sql in ["", "/* only */", "SELECT 1; SELECT 2", "SELECT id FROM ("] {
            assert!(verify(sql, 0).is_err(), "{sql}");
        }
        verify("SELECT ';';", 0).unwrap();
    }
}
