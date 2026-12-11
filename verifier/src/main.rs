use std::io::{self, Read};
use std::process::ExitCode;
use terlan_postgres_verify::verify;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let count = match args.as_slice() {
        [count] => count.parse::<usize>().ok(),
        _ => None,
    };
    let analyze = args.as_slice() == ["--analyze"];
    if count.is_none() && !analyze {
        eprintln!("usage: terlan-postgres-verify <parameter-count> < bound-query.sql, or --analyze < request.json");
        return ExitCode::from(2);
    };
    let mut sql = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut sql) {
        eprintln!("cannot read SQL: {error}");
        return ExitCode::FAILURE;
    }
    let result = if analyze {
        terlan_postgres_verify::analyze_request(sql.as_bytes()).map(|result| println!("{result}"))
    } else {
        verify(&sql, count.expect("validated count"))
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
