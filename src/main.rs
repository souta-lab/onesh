use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let argv0 = args.first().cloned().unwrap_or_default();
    let argv0_name = Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("onesh")
        .to_string();
    let force_main = std::env::var("ONESH_FORCE_MAIN").ok().as_deref() == Some("1");

    if !force_main {
        match argv0_name.as_str() {
            "agent" => std::process::exit(onesh::agent_cli::run_agent_cli(&args[1..])),
            "instructions" => {
                std::process::exit(onesh::instructions::run_instructions_cli(&args[1..]))
            }
            "search" => {
                let rt = build_runtime();
                let code = rt.block_on(onesh::search::run_search_cli(&args[1..]));
                std::process::exit(code);
            }
            _ => {}
        }
        if let Some(first) = args.get(1).map(|s| s.as_str()) {
            match first {
                "agent" => std::process::exit(onesh::agent_cli::run_agent_cli(&args[2..])),
                "instructions" => {
                    std::process::exit(onesh::instructions::run_instructions_cli(&args[2..]))
                }
                "search" => {
                    let rt = build_runtime();
                    let code = rt.block_on(onesh::search::run_search_cli(&args[2..]));
                    std::process::exit(code);
                }
                _ => {}
            }
        }
    }

    let rt = build_runtime();
    let code = rt.block_on(onesh::cli::run_onesh(&args[1..]));
    std::process::exit(code);
}

fn build_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("building tokio runtime")
}
