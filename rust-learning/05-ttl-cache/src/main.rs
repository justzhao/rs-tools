//! # 05 带 TTL 的 RESP 内存缓存（ttl-cache）
//!
//! 学习要点
//! - 二进制协议：read_command 手写 RESP 数组及 Bulk String 的长度解析，按字节读取内容。
//! - 枚举与模式匹配：Reply 表示四类响应，write_to 将类型化结果编码为 RESP 字节。
//! - 共享所有权：Arc 让连接线程和清理线程共享缓存，Mutex 保护 HashMap 的读写。
//! - 锁的生命周期：MutexGuard 在作用域结束时释放，随后才进行网络响应写入。
//! - TTL：使用单调时钟 Instant 保存过期时间，get_live 惰性删除，后台线程主动清理。
//! - 借用与所有权：缓存返回拥有所有权的 Vec<u8>，响应可以在释放锁后继续使用。
//!
//! 建议阅读顺序：read_command → execute → get_live → Reply::write_to → handle。
//! 运行 demo_ttl_cache，观察 SET、GET、TTL 及过期后的空值响应。

use std::collections::HashMap;
use std::env;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

struct Entry {
    value: Vec<u8>,
    expires: Option<Instant>,
}

type Cache = Arc<Mutex<HashMap<Vec<u8>, Entry>>>;

// RESP 响应的四种类型。数据操作只返回类型化结果，协议编码统一在 write_to 中完成。
enum Reply {
    Simple(&'static str),
    Error(&'static str),
    Integer(i64),
    Bulk(Option<Vec<u8>>),
}

impl Reply {
    fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Simple(text) => write!(writer, "+{text}\r\n"),
            Self::Error(text) => write!(writer, "-ERR {text}\r\n"),
            Self::Integer(value) => write!(writer, ":{value}\r\n"),
            Self::Bulk(None) => writer.write_all(b"$-1\r\n"),
            Self::Bulk(Some(value)) => {
                // Bulk String 的长度是字节数，因此能承载中文、空字节等二进制数据。
                write!(writer, "${}\r\n", value.len())?;
                writer.write_all(value)?;
                writer.write_all(b"\r\n")
            }
        }
    }
}

fn main() -> io::Result<()> {
    let address = env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:6380".to_string());
    let listener = TcpListener::bind(&address)?;
    let cache = Cache::default();
    // 主动过期：后台线程定期扫描，回收不再被访问的过期键。
    let cleaner = Arc::clone(&cache);
    thread::spawn(move || loop {
        thread::sleep(Duration::from_secs(1));
        cleaner
            .lock()
            .unwrap()
            .retain(|_, entry| !is_expired(entry));
    });
    println!("Redis RESP server: {address}");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let cache = Arc::clone(&cache);
                thread::spawn(move || {
                    if let Err(error) = handle(stream, cache) {
                        eprintln!("{error}");
                    }
                });
            }
            Err(error) => eprintln!("{error}"),
        }
    }
    Ok(())
}

fn is_expired(entry: &Entry) -> bool {
    entry
        .expires
        .is_some_and(|expires| expires <= Instant::now())
}

fn handle(stream: TcpStream, cache: Cache) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(300)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(stream);
    loop {
        let command = match read_command(&mut reader) {
            Ok(Some(command)) => command,
            Ok(None) => return Ok(()),
            Err(error) => {
                Reply::Error("invalid RESP request").write_to(reader.get_mut())?;
                return Err(error);
            }
        };
        let quit = command
            .first()
            .is_some_and(|name| name.eq_ignore_ascii_case(b"QUIT"));
        // MutexGuard 在块末尾 drop，网络写入时其他客户端仍可操作 HashMap。
        let response = {
            let mut data = cache.lock().unwrap();
            execute(&command, &mut data)
        };
        response.write_to(reader.get_mut())?;
        if quit {
            return Ok(());
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid RESP frame")
}

fn read_line(reader: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    if reader.take(4096).read_until(b'\n', &mut line)? == 0 {
        return Ok(None);
    }
    if !line.ends_with(b"\r\n") {
        return Err(invalid());
    }
    line.truncate(line.len() - 2);
    Ok(Some(line))
}

fn parse_usize(bytes: &[u8]) -> io::Result<usize> {
    std::str::from_utf8(bytes)
        .map_err(|_| invalid())?
        .parse()
        .map_err(|_| invalid())
}

fn read_command(reader: &mut impl BufRead) -> io::Result<Option<Vec<Vec<u8>>>> {
    let Some(line) = read_line(reader)? else {
        return Ok(None);
    };
    // RESP2 数组格式: *2\r\n$3\r\nGET\r\n$3\r\nkey\r\n
    if let Some(count) = line.strip_prefix(b"*") {
        let count = parse_usize(count)?;
        if count == 0 || count > 64 {
            return Err(invalid());
        }
        let mut args = Vec::with_capacity(count);
        let mut total_bytes = 0;
        for _ in 0..count {
            let header = read_line(reader)?.ok_or_else(invalid)?;
            let length = parse_usize(header.strip_prefix(b"$").ok_or_else(invalid)?)?;
            if length > 1024 * 1024 || total_bytes + length > 4 * 1024 * 1024 {
                return Err(invalid());
            }
            total_bytes += length;
            let mut value = vec![0; length];
            reader.read_exact(&mut value)?;
            let mut end = [0; 2];
            reader.read_exact(&mut end)?;
            if end != *b"\r\n" {
                return Err(invalid());
            }
            args.push(value);
        }
        return Ok(Some(args));
    }

    // 额外支持纯文本命令，便于用 nc 手动实验。
    Ok(Some(
        line.split(|byte| byte.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
            .map(|part| part.to_vec())
            .collect(),
    ))
}

fn seconds(bytes: &[u8]) -> Option<u64> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

// 惰性过期：访问键之前先检查过期时间，即使后台扫描还没运行也不会读到旧值。
fn get_live<'a>(data: &'a mut HashMap<Vec<u8>, Entry>, key: &[u8]) -> Option<&'a mut Entry> {
    if data.get(key).is_some_and(is_expired) {
        data.remove(key);
    }
    data.get_mut(key)
}

fn execute(args: &[Vec<u8>], data: &mut HashMap<Vec<u8>, Entry>) -> Reply {
    let Some(command) = args.first() else {
        return Reply::Error("empty command");
    };
    let command = command.to_ascii_uppercase();
    let ok = Reply::Simple("OK");
    let invalid_args = Reply::Error("wrong number of arguments or invalid option");

    match (command.as_slice(), args) {
        (b"PING", [_]) => Reply::Simple("PONG"),
        (b"PING" | b"ECHO", [_, value]) => Reply::Bulk(Some(value.clone())),
        (b"QUIT", [_]) => ok,
        (b"CLIENT", [_, option, ..]) if option.eq_ignore_ascii_case(b"SETINFO") => ok,
        (b"SELECT", [_, index]) if index.as_slice() == b"0" => ok,
        // 返回拥有所有权的 Vec，保证响应可以在释放 HashMap 锁后发送。
        (b"GET", [_, key]) => Reply::Bulk(get_live(data, key).map(|entry| entry.value.clone())),
        (b"SET", [_, key, value]) => {
            data.insert(
                key.clone(),
                Entry {
                    value: value.clone(),
                    expires: None,
                },
            );
            ok
        }
        (b"SET", [_, key, value, option, ttl]) if option.eq_ignore_ascii_case(b"EX") => {
            let Some(expires) = seconds(ttl)
                .filter(|&ttl| ttl > 0)
                .and_then(|ttl| Instant::now().checked_add(Duration::from_secs(ttl)))
            else {
                return invalid_args;
            };
            data.insert(
                key.clone(),
                Entry {
                    value: value.clone(),
                    expires: Some(expires),
                },
            );
            ok
        }
        (b"DEL", [_, keys @ ..]) if !keys.is_empty() => {
            let mut removed = 0;
            for key in keys {
                if get_live(data, key).is_some() {
                    data.remove(key);
                    removed += 1;
                }
            }
            Reply::Integer(removed)
        }
        (b"EXPIRE", [_, key, ttl]) => {
            let Some(ttl) = seconds(ttl) else {
                return invalid_args;
            };
            let Some(expires) = Instant::now().checked_add(Duration::from_secs(ttl)) else {
                return invalid_args;
            };
            if let Some(entry) = get_live(data, key) {
                entry.expires = Some(expires);
                Reply::Integer(1)
            } else {
                Reply::Integer(0)
            }
        }
        (b"TTL", [_, key]) => match get_live(data, key) {
            None => Reply::Integer(-2),
            Some(Entry { expires: None, .. }) => Reply::Integer(-1),
            Some(Entry {
                expires: Some(expires),
                ..
            }) => {
                Reply::Integer(expires.saturating_duration_since(Instant::now()).as_secs() as i64)
            }
        },
        (
            b"PING" | b"ECHO" | b"GET" | b"SET" | b"DEL" | b"EXPIRE" | b"TTL" | b"QUIT" | b"SELECT",
            _,
        ) => invalid_args,
        _ => Reply::Error("unknown command"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(client: &mut BufReader<TcpStream>, request: &[u8], expected: &[u8]) {
        client.get_mut().write_all(request).unwrap();
        let mut actual = vec![0; expected.len()];
        client.read_exact(&mut actual).unwrap();
        println!("RESP: {:?}", String::from_utf8_lossy(&actual));
        assert_eq!(actual, expected);
    }

    #[test]
    fn demo_ttl_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let cache = Cache::default();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream, cache).unwrap();
        });
        let mut client = BufReader::new(client);

        exchange(&mut client, b"*1\r\n$4\r\nPING\r\n", b"+PONG\r\n");
        exchange(
            &mut client,
            b"*5\r\n$3\r\nSET\r\n$4\r\nname\r\n$4\r\nRust\r\n$2\r\nEX\r\n$1\r\n1\r\n",
            b"+OK\r\n",
        );
        exchange(
            &mut client,
            b"*2\r\n$3\r\nGET\r\n$4\r\nname\r\n",
            b"$4\r\nRust\r\n",
        );

        // 真实等待 TTL 到期，再验证 GET 与 TTL 的 RESP 空值/整数编码。
        thread::sleep(Duration::from_millis(1100));
        exchange(
            &mut client,
            b"*2\r\n$3\r\nGET\r\n$4\r\nname\r\n",
            b"$-1\r\n",
        );
        exchange(
            &mut client,
            b"*2\r\n$3\r\nTTL\r\n$4\r\nname\r\n",
            b":-2\r\n",
        );
        exchange(&mut client, b"*1\r\n$4\r\nQUIT\r\n", b"+OK\r\n");
        server.join().unwrap();
    }
}
