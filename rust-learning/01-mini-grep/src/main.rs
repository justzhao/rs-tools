use regex::RegexBuilder;
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1).peekable();
    let ignore_case = args.peek().is_some_and(|arg| arg == "-i");
    if ignore_case {
        args.next();
    }
    let Some(pattern) = args.next() else {
        println!("用法: cargo run -- [-i] <正则表达式> <文件>...");
        return Ok(());
    };
    let files: Vec<_> = args.collect();
    if files.is_empty() {
        return Err("请指定至少一个文本文件".into());
    }

    let regex = RegexBuilder::new(&pattern)
        .case_insensitive(ignore_case)
        .build()?;
    let mut failed = false;
    for path in files {
        if let Err(error) = search(&path, &regex) {
            eprintln!("{path}: {error}");
            failed = true;
        }
    }
    if failed {
        std::process::exit(2);
    }
    Ok(())
}

fn search(path: &str, regex: &regex::Regex) -> io::Result<()> {
    let reader = BufReader::new(File::open(path)?);
    // 逐行读取，只保留当前行。enumerate 给出从 0 开始的行号。
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        if regex.is_match(line.as_str()) {
            println!("{path}:{}:{line}", index + 1);
        }
    }
    Ok(())
}
