//! # 03 多线程目录大小统计（dir-size）
//!
//! 学习要点
//! - 文件元数据：遍历目录收集 PathBuf，再通过 metadata.len 读取文件逻辑字节数。
//! - 数据并行：Rayon 的 par_iter 将独立文件的统计任务分配给工作线程。
//! - map、fold、reduce：使用相同的 Stats::merge，比较串行累加与并行局部结果合并。
//! - 并行归约：merge 满足结合律，初始值 Stats::default 是合并的单位元。
//! - 共享进度：多个线程可以安全地更新同一个 ProgressBar，观察任务完成情况。
//! - 性能测量：Instant 分别测量扫描、串行统计及并行统计耗时。
//!
//! 建议阅读顺序：collect_paths → file_stats → Stats::merge → summarize。
//! 运行 demo_dir_size，对照串行、并行的执行时间与最终统计结果。

use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

const EXAMPLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src");

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Stats {
    bytes: u64,
    files: u64,
    errors: u64,
}

impl Stats {
    // 加法满足结合律，因此分组方式不会改变最终统计结果。
    fn merge(self, other: Self) -> Self {
        Self {
            bytes: self.bytes + other.bytes,
            files: self.files + other.files,
            errors: self.errors + other.errors,
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = env::args().skip(1).peekable();
    let compare = args.peek().is_some_and(|arg| arg == "--compare");
    if compare {
        args.next();
    }
    let root = args.next().unwrap_or_else(|| EXAMPLE_DIR.to_owned());
    let scan_start = Instant::now();
    let (paths, scan_errors) = collect_paths(Path::new(&root));

    println!("目录遍历耗时: {:?}", scan_start.elapsed());
    let (stats, read_failed) = if compare {
        let (serial, serial_time) = summarize(&paths, false)?;
        let (parallel, parallel_time) = summarize(&paths, true)?;
        println!("串行: {serial_time:?}，统计: {serial:?}");
        println!("并行: {parallel_time:?}，统计: {parallel:?}");
        if !parallel_time.is_zero() {
            println!(
                "串行/并行耗时比: {:.2}x",
                serial_time.as_secs_f64() / parallel_time.as_secs_f64()
            );
        }
        if serial != parallel {
            eprintln!("两次统计结果不同，目录可能在统计期间发生了变化");
        }
        (parallel, serial.errors > 0 || parallel.errors > 0)
    } else {
        let (parallel, elapsed) = summarize(&paths, true)?;
        println!("并行统计耗时: {elapsed:?}");
        (parallel, parallel.errors > 0)
    };
    print_stats(&root, stats, scan_errors);
    if read_failed || scan_errors > 0 {
        std::process::exit(1);
    }
    Ok(())
}

fn collect_paths(root: &Path) -> (Vec<PathBuf>, u64) {
    let mut paths = Vec::new();
    let mut scan_errors = 0;
    // 不跟随符号链接，避免目录环。
    for entry in WalkDir::new(root) {
        match entry {
            Ok(entry) if entry.file_type().is_file() => paths.push(entry.into_path()),
            Ok(_) => {}
            Err(error) => {
                eprintln!("{error}");
                scan_errors += 1;
            }
        }
    }
    (paths, scan_errors)
}

fn summarize(
    paths: &[PathBuf],
    parallel: bool,
) -> Result<(Stats, Duration), Box<dyn std::error::Error>> {
    let progress = ProgressBar::new(paths.len() as u64);
    progress.set_style(ProgressStyle::with_template(
        "{spinner:.green} [{bar:40.cyan/blue}] {pos}/{len} {elapsed_precise}",
    )?);
    let start = Instant::now();

    let measure = |path: &PathBuf| {
        let stats = file_stats(path, &progress);
        progress.inc(1);
        stats
    };
    let stats = if parallel {
        println!("Rayon 工作线程数: {}", rayon::current_num_threads());
        // map 将每个文件转换为局部统计，reduce 在不同线程的局部结果间做合并。
        paths
            .par_iter()
            .map(measure)
            .reduce(Stats::default, Stats::merge)
    } else {
        // 使用相同的 map 与 merge，串行的 fold 从左到右积累。
        paths
            .iter()
            .map(measure)
            .fold(Stats::default(), Stats::merge)
    };
    let elapsed = start.elapsed();
    progress.finish_and_clear();
    Ok((stats, elapsed))
}

fn file_stats(path: &Path, progress: &ProgressBar) -> Stats {
    match fs::metadata(path) {
        Ok(metadata) => Stats {
            bytes: metadata.len(),
            files: 1,
            errors: 0,
        },
        Err(error) => {
            progress.println(format!("{}: {error}", path.display()));
            Stats {
                errors: 1,
                ..Stats::default()
            }
        }
    }
}

fn print_stats(root: &str, stats: Stats, scan_errors: u64) {
    println!("目录: {root}");
    println!("文件: {}", stats.files);
    println!("大小: {} ({} bytes)", human_size(stats.bytes), stats.bytes);
    println!("错误: {}", stats.errors + scan_errors);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_dir_size() {
        // 临时目录在测试结束后自动清理，文件内容和长度完全可控。
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        fs::create_dir(dir.path().join("nested")).unwrap();
        fs::write(dir.path().join("nested/b.txt"), b"rust").unwrap();

        let (paths, errors) = collect_paths(dir.path());
        assert_eq!(errors, 0);
        let (serial, serial_time) = summarize(&paths, false).unwrap();
        let (parallel, parallel_time) = summarize(&paths, true).unwrap();
        assert_eq!(serial, parallel);
        assert_eq!(
            parallel,
            Stats {
                bytes: 9,
                files: 2,
                errors: 0
            }
        );
        println!("串行: {serial_time:?}，并行: {parallel_time:?}");
        print_stats(dir.path().to_str().unwrap(), parallel, errors);
    }
}
