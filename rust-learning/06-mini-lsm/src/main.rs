//! # 06 LSM-Tree 持久化 KV 引擎（mini-lsm）
//!
//! 学习要点
//! - WAL：put 按追加日志、sync_data、更新内存的顺序执行，重启时 open 重放完整记录。
//! - MemTable：使用 BTreeMap 保存有序键值，None 表示删除标记（tombstone）。
//! - SSTable：达到阈值后 flush，将内存数据写入不可变的有序表，再清理 WAL。
//! - 可靠落盘：临时文件写入、同步、原子重命名，确保新表完整后才删除旧数据。
//! - 多路归并：TableCursor 每次保存一条记录，merge_tables 选择最小键并保留最新版本。
//! - Rust 资源管理：File、BufReader、Result、文件锁和作用域共同管理存储资源。
//!
//! 建议阅读顺序：Engine::open → put/get → flush → write_table → merge_tables。
//! 运行 demo_lsm，观察 WAL 文件、重启恢复及归并后保留的最新值和删除标记。

use fs2::FileExt;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Row = (String, Option<String>);
type MemTable = BTreeMap<String, Option<String>>;

const FLUSH_THRESHOLD: usize = 4;
const COMPACT_THRESHOLD: usize = 3;

struct Engine {
    dir: PathBuf,
    _lock: File,
    wal: File,
    mem: MemTable,
    sstables: Vec<(u64, PathBuf)>,
    next_id: u64,
}

impl Engine {
    fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("LOCK"))?;
        FileExt::try_lock_exclusive(&lock)?;

        let mut sstables = Vec::new();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "sst") {
                if let Some(id) = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.parse::<u64>().ok())
                {
                    sstables.push((id, path));
                }
            }
        }
        sstables.sort_by_key(|(id, _)| *id);
        let next_id = sstables.last().map_or(1, |(id, _)| id + 1);
        let wal_path = dir.join("wal.log");
        // Windows 上 append 句柄没有 FILE_WRITE_DATA，后续 set_len 会报拒绝访问。
        let mut wal: File = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&wal_path)?;

        // 恢复 WAL 中已完整写入的记录，截掉崩溃时可能留下的半行。
        let mut reader = BufReader::new(File::open(&wal_path)?);
        let mut mem = MemTable::new();
        let mut complete_bytes = 0;
        loop {
            let mut line = Vec::new();
            if reader.read_until(b'\n', &mut line)? == 0 || !line.ends_with(b"\n") {
                break;
            }
            let (key, value): Row = serde_json::from_slice(&line)?;
            mem.insert(key, value);
            complete_bytes += line.len() as u64;
        }
        wal.set_len(complete_bytes)?;
        wal.seek(SeekFrom::End(0))?;
        wal.sync_all()?;
        sync_dir(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            _lock: lock,
            wal,
            mem,
            sstables,
            next_id,
        })
    }

    fn put(&mut self, key: String, value: Option<String>) -> Result<()> {
        // 先持久化 WAL，再修改内存，保证重启后能恢复变更。
        let mut line = serde_json::to_vec(&(&key, &value))?;
        line.push(b'\n');
        self.wal.write_all(&line)?;
        self.wal.sync_data()?;
        self.mem.insert(key, value);
        if self.mem.len() >= FLUSH_THRESHOLD {
            self.flush()?;
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<String>> {
        if let Some(value) = self.mem.get(key) {
            return Ok(value.clone());
        }
        // 最新的 SSTable 优先；None 是删除标记（tombstone）。
        for (_, path) in self.sstables.iter().rev() {
            for line in BufReader::new(File::open(path)?).lines() {
                let (stored_key, value): Row = serde_json::from_str(&line?)?;
                match stored_key.as_str().cmp(key) {
                    std::cmp::Ordering::Equal => return Ok(value),
                    std::cmp::Ordering::Greater => break,
                    std::cmp::Ordering::Less => {}
                }
            }
        }
        Ok(None)
    }

    fn flush(&mut self) -> Result<()> {
        if !self.mem.is_empty() {
            let (id, path) = self.write_table(|file| {
                // BTreeMap 本身按 key 排序，写出的 SSTable 天然有序。
                for (key, value) in &self.mem {
                    serde_json::to_writer(&mut *file, &(key, value))?;
                    file.write_all(b"\n")?;
                }
                Ok(())
            })?;
            self.sstables.push((id, path));
            self.next_id += 1;
            // SSTable 完整落盘后才能清理 WAL。
            self.wal.set_len(0)?;
            self.wal.seek(SeekFrom::Start(0))?;
            self.wal.sync_all()?;
            self.mem.clear();
            println!("flushed SSTable {id}");
        }
        if self.sstables.len() >= COMPACT_THRESHOLD {
            self.compact()?;
        }
        Ok(())
    }

    // 统一 SSTable 的落盘顺序，写入数据可以来自 MemTable，也可以来自归并流。
    fn write_table(
        &self,
        write_rows: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<(u64, PathBuf)> {
        let id = self.next_id;
        let path = self.dir.join(format!("{id:020}.sst"));
        let temp = self.dir.join(format!("{id:020}.tmp"));
        let mut file = File::create(&temp)?;

        write_rows(&mut file)?;
        file.sync_all()?;
        fs::rename(temp, &path)?;
        sync_dir(&self.dir)?;
        Ok((id, path))
    }

    fn compact(&mut self) -> Result<()> {
        if self.sstables.len() < 2 {
            return Ok(());
        }
        let new_table = self.write_table(|file| merge_tables(&self.sstables, file))?;
        self.next_id += 1;
        // 新表先落盘，再删除旧表；中途终止仍能读取最新版本。
        for (_, path) in &self.sstables {
            fs::remove_file(path)?;
        }
        sync_dir(&self.dir)?;
        self.sstables = vec![new_table];
        println!("compacted SSTables");
        Ok(())
    }
}

// 每个 SSTable 游标只保留当前一条记录，合并时无需把全部表加载到内存。
struct TableCursor {
    reader: BufReader<File>,
    current: Option<Row>,
}

impl TableCursor {
    fn open(path: &Path) -> Result<Self> {
        let mut cursor = Self {
            reader: BufReader::new(File::open(path)?),
            current: None,
        };
        cursor.advance()?;
        Ok(cursor)
    }

    fn advance(&mut self) -> Result<()> {
        let mut line = String::new();
        self.current = if self.reader.read_line(&mut line)? == 0 {
            None
        } else {
            Some(serde_json::from_str(&line)?)
        };
        Ok(())
    }
}

fn merge_tables(tables: &[(u64, PathBuf)], output: &mut File) -> Result<()> {
    // SSTable 按从旧到新的时间顺序排列。
    let mut cursors: Vec<_> = tables
        .iter()
        .map(|(_, path)| TableCursor::open(path))
        .collect::<Result<_>>()?;

    // 多路归并：每次选所有当前记录中最小的 key，并将具有该 key 的游标向前移动。
    while let Some(key) = cursors
        .iter()
        .filter_map(|cursor| cursor.current.as_ref().map(|(key, _)| key))
        .min()
        .cloned()
    {
        let mut latest = None;
        for cursor in &mut cursors {
            if cursor
                .current
                .as_ref()
                .is_some_and(|(current_key, _)| current_key == &key)
            {
                // 后出现的是更新的表，覆盖旧值。None 形式的 tombstone 也要保留。
                latest = cursor.current.take();
                cursor.advance()?;
            }
        }
        if let Some(row) = latest {
            serde_json::to_writer(&mut *output, &row)?;
            output.write_all(b"\n")?;
        }
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

fn main() -> Result<()> {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "lsm-data".to_string());
    let mut engine = Engine::open(Path::new(&dir))?;
    println!("mini LSM: {dir}");
    println!("命令: set <key> <value> | get <key> | del <key> | flush | compact | status | quit");

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        print!("lsm> ");
        io::stdout().flush()?;
        let Some(line) = lines.next() else {
            break;
        };
        let line = line?;
        let mut args = line.trim().splitn(3, ' ');
        match (args.next(), args.next(), args.next()) {
            (Some("set"), Some(key), Some(value)) if !key.is_empty() => {
                engine.put(key.to_owned(), Some(value.to_owned()))?;
                println!("OK");
            }
            (Some("get"), Some(key), None) => match engine.get(key)? {
                Some(value) => println!("{value}"),
                None => println!("(nil)"),
            },
            (Some("del"), Some(key), None) => {
                engine.put(key.to_owned(), None)?;
                println!("OK");
            }
            (Some("flush"), None, None) => engine.flush()?,
            (Some("compact"), None, None) => {
                engine.flush()?;
                engine.compact()?;
            }
            (Some("status"), None, None) => {
                println!(
                    "MemTable: {}, SSTables: {}",
                    engine.mem.len(),
                    engine.sstables.len()
                );
                println!("WAL: {} bytes", engine.wal.metadata()?.len());
                for (id, path) in &engine.sstables {
                    println!("  SSTable {id}: {} bytes", fs::metadata(path)?.len());
                }
            }
            (Some("quit"), None, None) => break,
            (Some(""), None, None) => {}
            _ => println!("无效命令"),
        }
    }
    // 少量数据留在 WAL 中，便于下次启动观察恢复过程。
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_lsm() {
        let dir = tempfile::tempdir().unwrap();
        // 作用域结束后 Engine 被释放，相当于退出进程并关闭数据文件。
        {
            let mut engine = Engine::open(dir.path()).unwrap();
            for (key, value) in [("b", "2"), ("a", "1"), ("d", "4"), ("c", "3")] {
                engine.put(key.to_owned(), Some(value.to_owned())).unwrap();
            }
            assert_eq!(engine.sstables.len(), 1);
            engine.put("a".to_owned(), Some("new".to_owned())).unwrap();
            engine.put("b".to_owned(), None).unwrap();
            assert_eq!(engine.mem.len(), 2);
            println!(
                "WAL: {}",
                fs::read_to_string(dir.path().join("wal.log")).unwrap()
            );
        }

        // 重新打开时，从 WAL 恢复未 flush 的更新和删除。
        {
            let mut engine = Engine::open(dir.path()).unwrap();
            assert_eq!(engine.get("a").unwrap().as_deref(), Some("new"));
            assert_eq!(engine.get("b").unwrap(), None);
            engine.flush().unwrap();
            engine
                .put("a".to_owned(), Some("latest".to_owned()))
                .unwrap();
            engine.flush().unwrap(); // 第三个 SSTable 触发 compaction
            assert_eq!(engine.sstables.len(), 1);
            let merged = fs::read_to_string(&engine.sstables[0].1).unwrap();
            println!("归并后的 SSTable:\n{merged}");
            let rows: Vec<Row> = merged
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows[0], ("a".to_owned(), Some("latest".to_owned())));
            assert_eq!(rows[1], ("b".to_owned(), None));
        }

        let engine = Engine::open(dir.path()).unwrap();
        assert_eq!(engine.get("a").unwrap().as_deref(), Some("latest"));
        assert_eq!(engine.get("b").unwrap(), None);
        assert_eq!(engine.get("c").unwrap().as_deref(), Some("3"));
        assert_eq!(engine.get("d").unwrap().as_deref(), Some("4"));
    }
}
