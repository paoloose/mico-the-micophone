//! Every `mico …` command shown in the README and docs must still parse, so the docs cannot
//! drift from the CLI.

use clap::Parser;

#[path = "../src/args.rs"]
#[allow(dead_code)]
mod args;

/// Splits a shell line into words (double and single quotes; no escapes needed in the docs).
fn words(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote) = (Vec::new(), String::new(), None);
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[test]
fn documented_mico_commands_parse() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut checked = 0;
    for doc in ["README.md", "docs/plugins.md", "docs/development.md"] {
        let Ok(text) = std::fs::read_to_string(root.join(doc)) else {
            continue;
        };
        let mut in_code = false;
        for (n, raw) in text.lines().enumerate() {
            if raw.trim_start().starts_with("```") {
                in_code = !in_code;
                continue;
            }
            // `mico` lines inside code blocks, without comments and placeholders like <file>
            let line = raw.split(" #").next().unwrap_or("").trim();
            let line = line.strip_prefix("target/release/").unwrap_or(line);
            if !in_code || !line.starts_with("mico ") {
                continue;
            }
            let argv: Vec<String> = words(line)
                .into_iter()
                .map(|w| {
                    if w.starts_with('<') && w.ends_with('>') {
                        "x".to_string()
                    } else {
                        w
                    }
                })
                .collect();
            if argv.iter().any(|w| w.contains('|')) {
                // `mico daemon start|stop|restart` style summaries: check each alternative
                let i = argv.iter().position(|w| w.contains('|')).unwrap();
                for alt in argv[i].split('|') {
                    let mut a = argv.clone();
                    a[i] = alt.to_string();
                    if let Err(e) = args::Cli::try_parse_from(&a) {
                        panic!("{doc}:{}: `{}` does not parse:\n{e}", n + 1, a.join(" "));
                    }
                    checked += 1;
                }
                continue;
            }
            if let Err(e) = args::Cli::try_parse_from(&argv) {
                panic!("{doc}:{}: `{line}` does not parse:\n{e}", n + 1);
            }
            checked += 1;
        }
    }
    assert!(
        checked > 20,
        "only {checked} commands found; is the extraction broken?"
    );
}
