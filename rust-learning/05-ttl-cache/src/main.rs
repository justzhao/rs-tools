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

fn main() -> io::Result<()> {
    let address = env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:6380".to_string());
    let listener = TcpListener::bind(&address)?;
    let cache = Cache::default();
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
                reader
                    .get_mut()
                    .write_all(b"-ERR invalid RESP request\r\n")?;
                return Err(error);
            }
        };
        let quit = command
            .first()
            .is_some_and(|name| name.eq_ignore_ascii_case(b"QUIT"));
        // 只在读写 HashMap 时持锁，发送网络响应前释放锁。
        let response = execute(&command, &mut cache.lock().unwrap());
        reader.get_mut().write_all(&response)?;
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

fn integer(value: i64) -> Vec<u8> {
    format!(":{value}\r\n").into_bytes()
}

fn bulk(value: Option<&[u8]>) -> Vec<u8> {
    match value {
        Some(value) => {
            let mut response = format!("{}{}\r\n", '$', value.len()).into_bytes();
            response.extend_from_slice(value);
            response.extend_from_slice(b"\r\n");
            response
        }
        None => b"$-1\r\n".to_vec(),
    }
}

fn get_live<'a>(data: &'a mut HashMap<Vec<u8>, Entry>, key: &[u8]) -> Option<&'a mut Entry> {
    if data.get(key).is_some_and(is_expired) {
        data.remove(key);
    }
    data.get_mut(key)
}

fn execute(args: &[Vec<u8>], data: &mut HashMap<Vec<u8>, Entry>) -> Vec<u8> {
    let Some(command) = args.first() else {
        return b"-ERR empty command\r\n".to_vec();
    };
    let command = command.to_ascii_uppercase();
    let ok = b"+OK\r\n".to_vec();
    let invalid_args = b"-ERR wrong number of arguments or invalid option\r\n".to_vec();

    match (command.as_slice(), args) {
        (b"PING", [_]) => b"+PONG\r\n".to_vec(),
        (b"PING" | b"ECHO", [_, value]) => bulk(Some(value)),
        (b"QUIT", [_]) => ok,
        (b"CLIENT", [_, option, ..]) if option.eq_ignore_ascii_case(b"SETINFO") => ok,
        (b"SELECT", [_, index]) if index.as_slice() == b"0" => ok,
        (b"GET", [_, key]) => bulk(get_live(data, key).map(|entry| entry.value.as_slice())),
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
            integer(removed)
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
                integer(1)
            } else {
                integer(0)
            }
        }
        (b"TTL", [_, key]) => match get_live(data, key) {
            None => integer(-2),
            Some(Entry { expires: None, .. }) => integer(-1),
            Some(Entry {
                expires: Some(expires),
                ..
            }) => integer(expires.saturating_duration_since(Instant::now()).as_secs() as i64),
        },
        (
            b"PING" | b"ECHO" | b"GET" | b"SET" | b"DEL" | b"EXPIRE" | b"TTL" | b"QUIT" | b"SELECT",
            _,
        ) => invalid_args,
        _ => b"-ERR unknown command\r\n".to_vec(),
    }
}
