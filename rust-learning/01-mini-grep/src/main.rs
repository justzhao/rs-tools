use regex::{Regex, RegexBuilder};
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1).peekable();
    let mut ignore_case = false;
    let mut use_regex = false;
    while let Some(flag) = args.peek() {
        match flag.as_str() {
            "-i" => ignore_case = true,
            "-E" => use_regex = true,
            "--" => {
                args.next();
                break;
            }
            _ => break,
        }
        args.next();
    }
    let Some(pattern) = args.next() else {
        println!("用法: cargo run -- [-i] [-E] <搜索词> <文件>...");
        return Ok(());
    };
    let files: Vec<_> = args.collect();
    if files.is_empty() {
        return Err("请指定至少一个文本文件".into());
    }

    // 只有 -E 模式才使用正则库，并且只编译一次正则表达式。
    let regex = if use_regex {
        Some(
            RegexBuilder::new(&pattern)
                .case_insensitive(ignore_case)
                .build()?,
        )
    } else {
        None
    };
    let pattern = if ignore_case && !use_regex {
        pattern.to_lowercase()
    } else {
        pattern
    };
    let mut failed = false;
    for path in files {
        if let Err(error) = search(&path, &pattern, ignore_case, regex.as_ref()) {
            eprintln!("{path}: {error}");
            failed = true;
        }
    }
    if failed {
        std::process::exit(2);
    }
    Ok(())
}

fn search(path: &str, pattern: &str, ignore_case: bool, regex: Option<&Regex>) -> io::Result<()> {
    let reader = BufReader::new(File::open(path)?);
    // 逐行读取，只保留当前行。enumerate 给出从 0 开始的行号。
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        let matched = match regex {
            Some(regex) => regex.is_match(&line),
            None if ignore_case => find_literal(&line.to_lowercase(), pattern).is_some(),
            None => find_literal(&line, pattern).is_some(),
        };
        if matched {
            println!("{path}:{}:{line}", index + 1);
        }
    }
    Ok(())
}

// 返回借用自 line 的匹配片段，而不是创建一个新的 String。
// 生命周期 'a 表示返回的切片不能比输入 line 活得更久。
fn find_literal<'a>(line: &'a str, pattern: &str) -> Option<&'a str> {
    if pattern.is_empty() {
        return Some(&line[..0]);
    }

    // str 的 len 是字节数。char_indices 给出每个 UTF-8 字符的起始字节下标。
    for (start, _) in line.char_indices() {
        let end = start + pattern.len();

        // get(start..end) 尝试借用这一段字符串，越界或切到字符中间时返回 None。
        // 直接使用 &line[start..end] 在这两种情况下会 panic。
        if let Some(candidate) = line.get(start..end) {
            if candidate == pattern {
                return Some(candidate);
            }
        }
    }
    None
}
