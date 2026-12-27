use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::env;
use std::fs;
use walkdir::WalkDir;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let mut paths = Vec::new();
    let mut scan_errors = 0;

    // 不跟随符号链接，避免目录环。
    for entry in WalkDir::new(&root) {
        match entry {
            Ok(entry) if entry.file_type().is_file() => paths.push(entry.into_path()),
            Ok(_) => {}
            Err(error) => {
                eprintln!("{error}");
                scan_errors += 1;
            }
        }
    }

    let progress = ProgressBar::new(paths.len() as u64);
    progress.set_style(ProgressStyle::with_template(
        "{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} {elapsed_precise}",
    )?);

    // 并行读取文件元数据，每个线程产生局部统计，再通过 reduce 汇总。
    let (bytes, count, errors) = paths
        .par_iter()
        .map(|path| {
            let result = match fs::metadata(path) {
                Ok(metadata) => (metadata.len(), 1u64, 0u64),
                Err(error) => {
                    progress.println(format!("{}: {error}", path.display()));
                    (0, 0, 1)
                }
            };
            progress.inc(1);
            result
        })
        .reduce(|| (0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
    progress.finish_and_clear();

    println!("目录: {root}");
    println!("文件: {count}");
    println!("大小: {} ({bytes} bytes)", human_size(bytes));
    println!("错误: {}", errors + scan_errors);
    if errors + scan_errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn human_size(bytes: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < units.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.2} {}", units[unit])
}
