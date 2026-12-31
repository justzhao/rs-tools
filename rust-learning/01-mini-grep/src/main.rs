//! # 01 文本搜索（mini-grep）
//!
//! 学习要点
//! - 所有权与借用：String 拥有字符串数据，&str 借用其中的 UTF-8 字节。
//! - 字符串切片：char_indices 给出字符起始字节下标，get(start..end) 安全地获取切片。
//! - 生命周期：find_literal 返回的 &'a str 借用自 line，匹配时无需复制字符串。
//! - 迭代器：peekable 解析参数，BufRead::lines 与 enumerate 逐行读取并编号。
//! - 正则匹配：默认手写普通搜索，-E 模式通过 RegexBuilder 编译正则一次并重复匹配。
//!
//! 建议阅读顺序：main → search → find_literal → demo_grep。
//! 在 demo_grep 中打断点，观察中文字符的字节长度及每次候选切片。

use regex::{Regex, RegexBuilder};
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader};

const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/example.txt");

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
    // IDE 直接运行 main 时，使用内置文件和搜索词。
    let pattern = args.next().unwrap_or_else(|| "Rust".to_owned());
    let mut files: Vec<_> = args.collect();
    if files.is_empty() {
        files.push(EXAMPLE.to_owned());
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
    let pattern: String = if ignore_case && !use_regex {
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

fn search(
    path: &str,
    pattern: &str,
    ignore_case: bool,
    regex: Option<&Regex>,
) -> io::Result<usize> {
    let reader = BufReader::new(File::open(path)?);
    let mut count = 0;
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
            count += 1;
        }
    }
    Ok(count)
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

#[cfg(test)]
mod tests {
    use super::*;

    // 在 IDE 中点击 Run Test，直接执行真实文件搜索及字符串切片。
    #[test]
    fn demo_grep() {
        assert_eq!(find_literal("你好Rust", "Rust"), Some("Rust"));
        assert_eq!(find_literal("中a文", "a"), Some("a"));
        assert_eq!(find_literal("中文", ""), Some(""));
        assert_eq!(find_literal("中文", "不存在"), None);

        assert_eq!(search(EXAMPLE, "Rust", false, None).unwrap(), 2);
        assert_eq!(search(EXAMPLE, "切片", false, None).unwrap(), 1);
        assert_eq!(search(EXAMPLE, "rust", true, None).unwrap(), 3);
        let regex = RegexBuilder::new("rust|hello")
            .case_insensitive(true)
            .build()
            .unwrap();
        assert_eq!(search(EXAMPLE, "", false, Some(&regex)).unwrap(), 4);
    }
}
