//! # 04 HTTP/1.1 静态文件服务器（static-http）
//!
//! 学习要点
//! - TCP 字节流：TcpListener 接受连接，read 可能只收到部分数据，需要累积到 CRLF CRLF。
//! - 协议解析：parse_request 用借用自接收缓冲区的 &str 解析方法、路径、版本和请求头。
//! - 响应组成：手写状态行、Content-Type、Content-Length 和 Connection，HEAD 只返回头部。
//! - 文件路径：百分号解码、路径组件与 canonicalize 用于避免读取站点根目录之外的文件。
//! - 文件传输：read/write_all 经用户态缓冲区传输，Linux/macOS sendfile 在内核中发送文件。
//! - 线程和 I/O：每个连接独立处理，考虑部分写入、文件截断及读取超时。
//!
//! 建议阅读顺序：handle → parse_request → send_buffered → send_file。
//! 运行 demo_static_http，比较两种传输方式，并单步查看实际 HTTP 请求和响应字节。

use percent_encoding::percent_decode_str;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path};
use std::thread;
use std::time::Duration;

const PUBLIC_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/public");

fn main() -> io::Result<()> {
    let mut args = env::args().skip(1).peekable();
    let buffered = args.peek().is_some_and(|arg| arg == "--buffered");
    if buffered {
        args.next();
    }
    let root = args.next().unwrap_or_else(|| PUBLIC_DIR.to_owned());
    let address = args.next().unwrap_or_else(|| "127.0.0.1:8080".to_string());
    let root = fs::canonicalize(root)?;
    if !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "根路径必须是目录",
        ));
    }
    let listener = TcpListener::bind(&address)?;
    println!("http://{address} -> {}", root.display());

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let root = root.clone();
                thread::spawn(move || {
                    if let Err(error) = handle(stream, &root, buffered) {
                        eprintln!("{error}");
                    }
                });
            }
            Err(error) => eprintln!("{error}"),
        }
    }
    Ok(())
}

fn handle(mut stream: TcpStream, root: &Path, buffered: bool) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    // TCP 没有消息边界，需要持续读取，直到 HTTP 头部结束。
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    let header_end = loop {
        if let Some(end) = request.windows(4).position(|part| part == b"\r\n\r\n") {
            if end + 4 > 8192 {
                return error_response(&mut stream, "431 Request Header Fields Too Large", false);
            }
            break end;
        }
        if request.len() >= 8192 {
            return error_response(&mut stream, "431 Request Header Fields Too Large", false);
        }
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..count]);
    };

    let Ok(request) = parse_request(&request[..header_end]) else {
        return error_response(&mut stream, "400 Bad Request", false);
    };
    let method = request.method;
    let target = request.target;
    let head = method == "HEAD";
    println!(
        "{method} {target} {} ({} headers)",
        request.version,
        request.headers.len()
    );
    if method != "GET" && !head {
        return error_response(&mut stream, "405 Method Not Allowed", false);
    }

    let raw_path = target.split('?').next().unwrap_or_default();
    let Ok(decoded) = percent_decode_str(raw_path).decode_utf8() else {
        return error_response(&mut stream, "400 Bad Request", head);
    };
    let Some(relative) = decoded.strip_prefix('/') else {
        return error_response(&mut stream, "400 Bad Request", head);
    };
    if Path::new(relative)
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        || relative.contains('\\')
    {
        return error_response(&mut stream, "403 Forbidden", head);
    }

    let mut path = root.join(relative);
    if path.is_dir() {
        path.push("index.html");
    }
    let Ok(path) = fs::canonicalize(path) else {
        return error_response(&mut stream, "404 Not Found", head);
    };
    // canonicalize 也解析符号链接，防止读取根目录外的文件。
    if !path.starts_with(root) {
        return error_response(&mut stream, "403 Forbidden", head);
    }
    if !path.is_file() {
        return error_response(&mut stream, "404 Not Found", head);
    }

    let mut file = File::open(&path)?;
    let length = file.metadata()?.len();
    let mime = match path.extension().and_then(|ext| ext.to_str()) {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")?;
    if !head {
        if buffered {
            println!("发送 {length} bytes：用户态缓冲区");
            send_buffered(&mut file, &mut stream, length)?;
        } else {
            send_file(&mut file, &mut stream, length)?;
        }
    }
    Ok(())
}

// 各字段都是借用自 TCP 接收缓冲区的切片。
struct Request<'a> {
    method: &'a str,
    target: &'a str,
    version: &'a str,
    headers: Vec<(&'a str, &'a str)>,
}

fn parse_request(bytes: &[u8]) -> Result<Request<'_>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    let mut lines = text.split("\r\n");
    let mut words = lines.next().ok_or(())?.split_whitespace();
    let method = words.next().ok_or(())?;
    let target = words.next().ok_or(())?;
    let version = words.next().ok_or(())?;
    if words.next().is_some() || !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(());
    }

    let mut headers = Vec::new();
    let mut host_count = 0;
    for line in lines {
        // 每行由 header-name、冒号和 header-value 组成。
        let (name, value) = line.split_once(':').ok_or(())?;
        if name.is_empty() || name.bytes().any(|byte| !byte.is_ascii_graphic()) {
            return Err(());
        }
        let value = value.trim();
        if name.eq_ignore_ascii_case("Host") {
            if value.is_empty() {
                return Err(());
            }
            host_count += 1;
        }
        headers.push((name, value));
    }
    if version == "HTTP/1.1" && host_count != 1 {
        return Err(());
    }
    Ok(Request {
        method,
        target,
        version,
        headers,
    })
}

// 传统传输：read 把数据从内核交给用户态缓冲区，write_all 再交还给 socket。
fn send_buffered(file: &mut File, stream: &mut TcpStream, mut remaining: u64) -> io::Result<()> {
    let mut buffer = [0u8; 16 * 1024];
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let count = file.read(&mut buffer[..limit])?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "文件被截断"));
        }
        // write 可能只写出部分字节，write_all 会一直写完该切片。
        stream.write_all(&buffer[..count])?;
        remaining -= count as u64;
    }
    Ok(())
}

// Linux 的 sendfile 直接在内核内把文件数据交给 socket。
#[cfg(target_os = "linux")]
fn send_file(file: &mut File, stream: &mut TcpStream, mut remaining: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    println!("发送 {remaining} bytes：Linux sendfile");
    while remaining > 0 {
        let count = remaining.min(1024 * 1024) as usize;
        let sent = unsafe {
            libc::sendfile(
                stream.as_raw_fd(),
                file.as_raw_fd(),
                std::ptr::null_mut(),
                count,
            )
        };
        if sent < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS)) {
                println!("sendfile 不可用，切换到用户态缓冲区: {error}");
                return send_buffered(file, stream, remaining);
            }
            return Err(error);
        }
        if sent == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "文件被截断"));
        }
        remaining -= sent as u64;
    }
    Ok(())
}

// macOS 的 sendfile 使用输入文件偏移与 in/out 长度参数，签名与 Linux 不同。
#[cfg(target_os = "macos")]
fn send_file(file: &mut File, stream: &mut TcpStream, length: u64) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    use std::os::fd::AsRawFd;
    let mut offset = 0u64;
    println!("发送 {length} bytes：macOS sendfile");
    while offset < length {
        let mut sent = (length - offset).min(1024 * 1024) as libc::off_t;
        let result = unsafe {
            libc::sendfile(
                file.as_raw_fd(),
                stream.as_raw_fd(),
                offset as libc::off_t,
                &mut sent,
                std::ptr::null_mut(),
                0,
            )
        };
        // 即使系统调用返回错误，长度参数也可能报告已经成功发送的部分。
        offset += sent.max(0) as u64;
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted
                || (error.kind() == io::ErrorKind::WouldBlock && sent > 0)
            {
                continue;
            }
            if matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)
            ) {
                println!("sendfile 不可用，切换到用户态缓冲区: {error}");
                file.seek(SeekFrom::Start(offset))?;
                return send_buffered(file, stream, length - offset);
            }
            return Err(error);
        }
        if sent == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "文件被截断"));
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn send_file(file: &mut File, stream: &mut TcpStream, length: u64) -> io::Result<()> {
    send_buffered(file, stream, length)
}

fn error_response(stream: &mut TcpStream, status: &str, head: bool) -> io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", status.len())?;
    if !head {
        stream.write_all(status.as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(chunks: &[&[u8]], buffered: bool) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let root = fs::canonicalize(PUBLIC_DIR).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            handle(stream, &root, buffered).unwrap();
        });

        // 模拟 TCP 分段到达的 HTTP 请求。
        for chunk in chunks {
            client.write_all(chunk).unwrap();
        }
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        server.join().unwrap();
        response
    }

    #[test]
    fn demo_static_http() {
        let chunks: &[&[u8]] = &[b"GET / HTTP/1.1\r\nHo", b"st: localhost\r\n\r\n"];
        let expected_body = fs::read(Path::new(PUBLIC_DIR).join("index.html")).unwrap();
        for buffered in [false, true] {
            let response = request(chunks, buffered);
            let end = response
                .windows(4)
                .position(|bytes| bytes == b"\r\n\r\n")
                .unwrap();
            let header = std::str::from_utf8(&response[..end]).unwrap();
            println!("{header}");
            assert!(header.starts_with("HTTP/1.1 200 OK"));
            assert_eq!(&response[end + 4..], expected_body);
        }

        let response = request(&[b"HEAD / HTTP/1.1\r\nHost: localhost\r\n\r\n"], false);
        assert!(response.starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(response.ends_with(b"\r\n\r\n"));
        let response = request(
            &[b"GET /missing.html HTTP/1.1\r\nHost: localhost\r\n\r\n"],
            false,
        );
        assert!(response.starts_with(b"HTTP/1.1 404 Not Found"));
        assert!(parse_request(b"GET / HTTP/1.1").is_err());
    }
}
