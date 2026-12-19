// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--mcp-stdio") {
        if let Err(error) = contextbar_lib::run_mcp(args) {
            eprintln!("Context Bar MCP: {error}");
            std::process::exit(1);
        }
        return;
    }
    contextbar_lib::run()
}
