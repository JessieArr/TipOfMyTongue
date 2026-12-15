use std::{env, fs, path::Path, process::ExitCode};
use tomt::format::Source;

fn validate(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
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

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == "validate" => {
            let path = Path::new(path);
            match validate(path) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{}: {error}", path.display());
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("Usage: tomt validate <source.jsonl>");
            ExitCode::from(2)
        }
    }
}
