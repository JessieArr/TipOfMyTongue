use anyhow::{Context, Result};
use std::{env, fs, path::Path, process::ExitCode};
use tomt::{
    format::{ResourceKind, Source},
    http,
    local::{Config, Filters, LocalModel, ModelStore, Service, SourceEvent},
};

fn validate(path: &Path) -> Result<()> {
    let contents = fs::read_to_string(path)?;
    let source = Source::parse(&contents)?;
    let flat_facts = source
        .revisions()
        .iter()
        .filter(|row| row.revision.change.resource_kind() == ResourceKind::Fact)
        .count();
    println!(
        "{}: valid v{} source {} ({} flat facts; {} revisions; {} resources with competing heads)",
        path.display(),
        source.header().version,
        source.header().source_id,
        flat_facts,
        source.revisions().len() - flat_facts,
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

fn serve(config: Option<&Path>) -> Result<ExitCode> {
    let config = match config {
        Some(path) => Config::load(path)?,
        None => Config::for_directory(&env::current_dir()?)?,
    };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(http::serve(config))?;
    Ok(ExitCode::SUCCESS)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result: Result<ExitCode> = (|| match args.as_slice() {
        [] => serve(None),
        [command] if command == "serve" => serve(None),
        [command, path] if command == "validate" => {
            let path = Path::new(path);
            validate(path).with_context(|| path.display().to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        [command, path] if command == "serve" => serve(Some(Path::new(path))),
        [command, list] if command == "model" && list == "list" => {
            let store = ModelStore::shared()?;
            for model in LocalModel::ALL {
                println!(
                    "{}\t{}\t{}",
                    model.id(),
                    if store.installed(model) {
                        "installed"
                    } else {
                        "not installed"
                    },
                    store.path(model).display()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        [command, install, name] if command == "model" && install == "install" => {
            let model = LocalModel::parse(name.to_str().context("model name must be UTF-8")?)?;
            eprintln!(
                "Installing {} ({} MB)…",
                model.label(),
                model.size() / 1_000_000
            );
            println!(
                "Installed {} at {}",
                model.id(),
                ModelStore::shared()?.install(model)?.display()
            );
            Ok(ExitCode::SUCCESS)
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
                "Usage: tomt [serve [config.json]]\n       tomt validate <source.jsonl>\n       tomt reindex <config.json>\n       tomt search <config.json> <client> <query> [filters-json] [fact-budget]\n       tomt model list\n       tomt model install <potion-base-8m|bge-small-en-v1.5>"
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
