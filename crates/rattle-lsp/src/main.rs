use std::process::ExitCode;

use lsp_server::Connection;
use rattle_lsp::{run, IdeAnalysis};

const HELP: &str = "rattle-lsp: language server for Rattle (.rt)

USAGE:
    rattle-lsp [serve]       Run the language server over stdio (default)
    rattle-lsp rename [--root DIR]... [--apply] [--json] FILE:LINE:COL NEW_NAME
                             Rename an item across the workspace (dry run unless --apply)
    rattle-lsp check [--root DIR]... [--json] FILE...
                             Print syntax errors of .rt files
    rattle-lsp version       Print the version (also --version)
    rattle-lsp --help        Print this help

rename and check print their own help with --help. Positions are 1-based and
columns count UTF-16 code units. rename exits 0 when planned or applied, 2 when
refused, 1 on a usage or I/O error; check exits 0 when clean, 1 with findings,
2 on a usage or I/O error.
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

fn exit(code: i32) -> ExitCode {
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("rename") => return exit(rattle_lsp::cli::rename(&args[1..])),
        Some("check") => return exit(rattle_lsp::cli::check(&args[1..])),
        _ => {}
    }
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
