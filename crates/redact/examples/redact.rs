//! Text from stdin without its secrets; with `--list`, what was found.
//! `--train FILE...` makes the model of unusual words from those files.

use std::io::Read;

use wayrecall_redact::{Model, Redactor};

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let list = args.iter().any(|a| a == "--list");
    let mut redactor = Redactor::default();
    if let Some(at) = args.iter().position(|a| a == "--train") {
        let texts: Vec<String> = args[at + 1..]
            .iter()
            .take_while(|a| !a.starts_with("--"))
            .map(|p| String::from_utf8_lossy(&std::fs::read(p).unwrap_or_default()).into_owned())
            .collect();
        let model = Model::train(texts.iter().flat_map(|t| t.lines()));
        eprintln!("model of {} words", model.words());
        redactor = redactor.with_model(model);
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    if list {
        for f in redactor.find(&text) {
            let line = text[..f.range.start].lines().count().max(1);
            println!("{line}\t{}\t{}", f.kind, text[f.range].escape_debug());
        }
    } else {
        print!("{}", redactor.redact(&text));
    }
    Ok(())
}
