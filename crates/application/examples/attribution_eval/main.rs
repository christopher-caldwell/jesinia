//! Offline segment attribution evaluation. See `docs/attribution-evaluation.md`.
//! Reads only the files named, writes only stdout and never prints transcript text.
mod cases;
mod policy;
mod replay;

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let report = match args.first().map(String::as_str) {
        Some("synthetic") if args.len() == 1 => {
            serde_json::to_value(cases::report()).map_err(|e| e.to_string())
        }
        Some("replay") => replay::Inputs::parse(&args[1..])
            .and_then(|inputs| inputs.run())
            .and_then(|report| serde_json::to_value(report).map_err(|e| e.to_string())),
        _ => Err("usage: attribution_eval synthetic | replay --segments F --runs F [--tracks F] [--corrections F]".into()),
    };
    match report.and_then(|r| serde_json::to_string_pretty(&r).map_err(|e| e.to_string())) {
        Ok(text) => {
            println!("{text}");
            std::process::ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::FAILURE
        }
    }
}
