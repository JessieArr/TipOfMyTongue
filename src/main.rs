use anyhow::{Context, Result};
use std::{env, fs, path::Path, process::ExitCode, thread};
use tomt::{
    format::Source,
    local::{Config, Filters, Service, SourceEvent},
};

fn validate(path: &Path) -> Result<()> {
    let contents = fs::read_to_string(path)?;
    let source = Source::parse(&contents)?;
    println!(
        "{}: valid v{} source {} ({} revisions; {} resources with competing heads)",
        path.display(),
        source.header().version,
        source.header().source_id,
        source.revisions().len(),
        source
            .heads()
            .values()
            .filter(|heads| heads.len() > 1)
            .count()
    );
    Ok(())
}

fn print_events(events: Vec<SourceEvent>) -> Result<bool> {
    let mut all_available = true;
    for event in events {
        all_available &= !matches!(event, SourceEvent::Unavailable { .. });
        println!("{}", serde_json::to_string(&event)?);
    }
    Ok(all_available)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result: Result<ExitCode> = (|| match args.as_slice() {
        [command, path] if command == "validate" => {
            let path = Path::new(path);
            validate(path).with_context(|| path.display().to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        [command, path] if command == "serve" => {
            let mut service = Service::open(Config::load(Path::new(path))?)?;
            eprintln!(
                "tomt: installation {} (local filesystem only)",
                service.installation_id()
            );
            loop {
                print_events(service.reconcile())?;
                thread::sleep(service.poll_interval());
            }
        }
        [command, path] if command == "reindex" => {
            let mut service = Service::open(Config::load(Path::new(path))?)?;
            Ok(if print_events(service.reindex())? {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        [command, path, client, query, options @ ..]
            if command == "search" && options.len() <= 2 =>
        {
            let client = client.to_str().context("client name must be UTF-8")?;
            let query = query.to_str().context("query must be UTF-8")?;
            let mut service = Service::open(Config::load(Path::new(path))?)?;
            let filters = match options.first() {
                Some(json) => {
                    serde_json::from_str(json.to_str().context("filters must be UTF-8")?)?
                }
                None => Filters::default(),
            };
            let budget = match options.get(1) {
                Some(budget) => budget.to_str().context("budget must be UTF-8")?.parse()?,
                None => 20,
            };
            let result = service.search(client, query, &filters, budget)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(ExitCode::SUCCESS)
        }
        _ => {
            eprintln!(
                "Usage: tomt validate <source.jsonl>\n       tomt serve <config.json>\n       tomt reindex <config.json>\n       tomt search <config.json> <client> <query> [filters-json] [fact-budget]"
            );
            Ok(ExitCode::from(2))
        }
    })();
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}
