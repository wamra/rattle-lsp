use std::process::ExitCode;

use lsp_server::Connection;
use rattle_lsp::{run, IdeAnalysis};

const HELP: &str = "rattle-lsp: language server for Rattle (.rt)

USAGE:
    rattle-lsp [serve]       Run the language server over stdio (default)
    rattle-lsp version       Print the version (also --version)
    rattle-lsp --help        Print this help
";

fn serve() -> ExitCode {
    let (connection, io_threads) = Connection::stdio();
    let result = run(connection, Box::new(IdeAnalysis::new()));
    let io_result = io_threads.join();
    match (result, io_result) {
        (Ok(()), Ok(())) => ExitCode::SUCCESS,
        (Err(e), _) => {
            eprintln!("rattle-lsp: {e}");
            ExitCode::FAILURE
        }
        (Ok(()), Err(e)) => {
            eprintln!("rattle-lsp: io error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None | Some("serve") if args.len() <= 1 => serve(),
        Some("--version" | "-V" | "version") if args.len() == 1 => {
            println!("rattle-lsp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Some("--help" | "-h" | "help") if args.len() == 1 => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        _ => {
            eprint!("rattle-lsp: unrecognised arguments\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}
