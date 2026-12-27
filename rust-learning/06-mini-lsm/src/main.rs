use fs2::FileExt;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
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
        let wal = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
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
            let (id, path) = self.write_table(&self.mem)?;
            self.sstables.push((id, path));
            self.next_id += 1;
            // SSTable 完整落盘后才能清理 WAL。
            self.wal.set_len(0)?;
            self.wal.sync_all()?;
            self.mem.clear();
            println!("flushed SSTable {id}");
        }
        if self.sstables.len() >= COMPACT_THRESHOLD {
            self.compact()?;
        }
        Ok(())
    }

    fn write_table(&self, rows: &MemTable) -> Result<(u64, PathBuf)> {
        let id = self.next_id;
        let path = self.dir.join(format!("{id:020}.sst"));
        let temp = self.dir.join(format!("{id:020}.tmp"));
        let mut file = File::create(&temp)?;

        // BTreeMap 本身按 key 排序，写出的 SSTable 天然有序。
        for (key, value) in rows {
            serde_json::to_writer(&mut file, &(key, value))?;
            file.write_all(b"\n")?;
        }
        file.sync_all()?;
        fs::rename(temp, &path)?;
        sync_dir(&self.dir)?;
        Ok((id, path))
    }

    fn compact(&mut self) -> Result<()> {
        if self.sstables.len() < 2 {
            return Ok(());
        }
        let mut merged = MemTable::new();
        // 从旧到新覆盖同名 key，保留删除标记以支持崩溃恢复。
        for (_, path) in &self.sstables {
            for line in BufReader::new(File::open(path)?).lines() {
                let (key, value): Row = serde_json::from_str(&line?)?;
                merged.insert(key, value);
            }
        }
        let new_table = self.write_table(&merged)?;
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
            }
            (Some("quit"), None, None) => break,
            (Some(""), None, None) => {}
            _ => println!("无效命令"),
        }
    }
    // 少量数据留在 WAL 中，便于下次启动观察恢复过程。
    Ok(())
}
