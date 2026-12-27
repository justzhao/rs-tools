//! # 02 Markdown 死链检查（link-checker）
//!
//! 学习要点
//! - 文件系统遍历：用 Vec<PathBuf> 作为 DFS 栈，read_dir 获取子项，跳过符号链接。
//! - 路径与借用：Path 是借用的路径，PathBuf 拥有路径，join 解析相对链接。
//! - 错误传播：Result 与 ? 将当前任务的错误交给调用者，由外层继续处理其他任务。
//! - 并发调度：thread::scope 允许工作线程借用任务，AtomicUsize 为线程分配唯一索引。
//! - 线程通信：mpsc 多个发送端汇集检查结果，发送端全部释放后接收循环结束。
//! - 网络请求：复用 HTTP Client，设置请求超时，依据响应状态码判断链接有效性。
//!
//! 建议阅读顺序：scan_files → visit_path → check_concurrently → check_link。
//! 运行 demo_link_checker 和 demo_http_link，观察正常链接、死链和请求完成顺序。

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
const EXAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = env::args().nth(1).unwrap_or_else(|| EXAMPLES.to_owned());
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn demo_link_checker() {
        let mut links = Vec::new();
        assert_eq!(scan_files(Path::new(EXAMPLES), &mut links), 0);
        assert_eq!(links.len(), 3);
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .unwrap();
        // 示例中有一个明确的死链，另一个有效链接及一个跳过的锚点。
        assert_eq!(check_concurrently(&links, &client), 1);
    }

    #[test]
    fn demo_http_link() {
        // 在系统分配的临时端口启动一个最小 HTTP 后端，测试不依赖互联网。
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = format!("http://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .unwrap();
        });
        let client = Client::builder()
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .unwrap();
        let link = Link {
            source: PathBuf::from("demo.md"),
            target,
        };
        assert_eq!(check_concurrently(&[link], &client), 0);
        server.join().unwrap();
    }
}
