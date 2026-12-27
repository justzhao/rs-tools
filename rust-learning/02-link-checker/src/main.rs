use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag};
use reqwest::blocking::Client;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use std::{fs, io, thread};

struct Link {
    source: PathBuf,
    target: String,
}

type CheckResult = Result<bool, Box<dyn std::error::Error + Send + Sync>>;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let mut links = Vec::new();
    let mut errors = scan_files(Path::new(&root), &mut links);

    let client = Client::builder().timeout(Duration::from_secs(8)).build()?;
    errors += check_concurrently(&links, &client);

    println!("总链接数: {}, 问题数: {errors}", links.len());
    if errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}

// 手写 DFS：Vec 是待访问路径的栈。每次 pop 一个路径，目录的子项再压入栈。
fn scan_files(root: &Path, links: &mut Vec<Link>) -> usize {
    let mut pending = vec![root.to_path_buf()];
    let mut errors = 0;
    while let Some(path) = pending.pop() {
        if let Err(error) = visit_path(&path, &mut pending, links, &mut errors) {
            eprintln!("{}: {error}", path.display());
            errors += 1;
        }
    }
    errors
}

fn visit_path(
    path: &Path,
    pending: &mut Vec<PathBuf>,
    links: &mut Vec<Link>,
    errors: &mut usize,
) -> io::Result<()> {
    // symlink_metadata 不会跟随符号链接，因此目录环不会无限遍历。
    let file_type = fs::symlink_metadata(path)?.file_type();
    if file_type.is_dir() {
        for entry in fs::read_dir(path)? {
            match entry {
                Ok(entry) => pending.push(entry.path()),
                Err(error) => {
                    eprintln!("{}: {error}", path.display());
                    *errors += 1;
                }
            }
        }
    } else if file_type.is_file()
        && path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
    {
        let markdown = fs::read_to_string(path)?;
        // Markdown 语法交给 CommonMark 解析器，遍历和调度由自己实现。
        for event in Parser::new(&markdown) {
            if let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event {
                links.push(Link {
                    source: path.to_owned(),
                    target: dest_url.into_string(),
                });
            }
        }
    }
    Ok(())
}

fn check_concurrently(links: &[Link], client: &Client) -> usize {
    let next = AtomicUsize::new(0);
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..8.min(links.len()) {
            let sender = sender.clone();
            let next = &next;
            // scope 允许线程直接借用 links 和 client，退出前保证线程全部结束。
            scope.spawn(move || loop {
                // 原子自增让每个线程取得不同任务；任务耗时不同时也可以动态分配。
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(link) = links.get(index) else {
                    break;
                };
                if sender.send((index, check_link(link, client))).is_err() {
                    break;
                }
            });
        }
        // 所有 Sender 都销毁时，receiver 的迭代结束。
        drop(sender);
        let mut errors = 0;
        for (index, result) in receiver {
            let link = &links[index];
            let status = match result {
                Ok(true) => "OK".to_owned(),
                Ok(false) => "SKIP".to_owned(),
                Err(error) => {
                    errors += 1;
                    format!("BROKEN ({error})")
                }
            };
            println!("[{status}] {} -> {}", link.source.display(), link.target);
        }
        errors
    })
}

fn check_link(link: &Link, client: &Client) -> CheckResult {
    let url = &link.target;
    if url.starts_with("http://") || url.starts_with("https://") {
        let response = client.get(url).send()?;
        return if response.status().is_success() {
            Ok(true)
        } else {
            Err(response.status().to_string().into())
        };
    }
    // 跳过纯锚点及 mailto:、tel: 等其他 URI scheme。
    if url.is_empty()
        || url.starts_with('#')
        || url.contains("://")
        || url
            .split(['/', '#', '?'])
            .next()
            .is_some_and(|part| part.contains(':'))
    {
        return Ok(false);
    }

    let relative = url.split(['#', '?']).next().unwrap_or_default();
    let decoded = percent_decode_str(relative).decode_utf8()?;
    let path = link
        .source
        .parent()
        .unwrap_or(Path::new("."))
        .join(decoded.as_ref());
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(error) => {
            Err(io::Error::new(error.kind(), format!("{}: {error}", path.display())).into())
        }
    }
}
