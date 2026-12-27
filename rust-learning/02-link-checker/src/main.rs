use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag};
use rayon::prelude::*;
use reqwest::blocking::Client;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use walkdir::WalkDir;

struct Link {
    source: PathBuf,
    target: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let mut links = Vec::new();
    let mut errors = 0;

    for entry in WalkDir::new(root) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                eprintln!("{error}");
                errors += 1;
                continue;
            }
        };
        if !entry.file_type().is_file()
            || !entry
                .path()
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        match fs::read_to_string(entry.path()) {
            Ok(markdown) => {
                for event in Parser::new(&markdown) {
                    if let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) =
                        event
                    {
                        links.push(Link {
                            source: entry.path().to_owned(),
                            target: dest_url.into_string(),
                        });
                    }
                }
            }
            Err(error) => {
                eprintln!("{}: {error}", entry.path().display());
                errors += 1;
            }
        }
    }

    let client = Client::builder().timeout(Duration::from_secs(8)).build()?;
    // Rayon 把独立的阻塞请求和本地文件检查放到多个线程执行。
    let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build()?;
    let results: Vec<_> = pool.install(|| {
        links
            .par_iter()
            .map(|link| check_link(link, &client))
            .collect()
    });

    for (link, result) in links.iter().zip(results) {
        let status = match result {
            Ok(true) => "OK".to_string(),
            Ok(false) => "SKIP".to_string(),
            Err(reason) => {
                errors += 1;
                format!("BROKEN ({reason})")
            }
        };
        println!("[{status}] {} -> {}", link.source.display(), link.target);
    }

    println!("总链接数: {}, 问题数: {errors}", links.len());
    if errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn check_link(link: &Link, client: &Client) -> Result<bool, String> {
    let url = &link.target;
    if url.starts_with("http://") || url.starts_with("https://") {
        let response = client.get(url).send().map_err(|err| err.to_string())?;
        return if response.status().is_success() {
            Ok(true)
        } else {
            Err(response.status().to_string())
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
    let decoded = percent_decode_str(relative)
        .decode_utf8()
        .map_err(|err| err.to_string())?;
    let path = link
        .source
        .parent()
        .unwrap_or(Path::new("."))
        .join(decoded.as_ref());
    match fs::metadata(&path) {
        Ok(_) => Ok(true),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}
