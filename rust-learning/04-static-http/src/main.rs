use percent_encoding::percent_decode_str;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path};
use std::thread;
use std::time::Duration;

fn main() -> io::Result<()> {
    let root = env::args()
        .nth(1)
        .unwrap_or_else(|| format!("{}/public", env!("CARGO_MANIFEST_DIR")));
    let address = env::args()
        .nth(2)
        .unwrap_or_else(|| "127.0.0.1:8080".to_string());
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
                    if let Err(error) = handle(stream, &root) {
                        eprintln!("{error}");
                    }
                });
            }
            Err(error) => eprintln!("{error}"),
        }
    }
    Ok(())
}

fn handle(mut stream: TcpStream, root: &Path) -> io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    // TCP 没有消息边界，需要持续读取，直到 HTTP 头部结束。
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.windows(4).any(|part| part == b"\r\n\r\n") {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        request.extend_from_slice(&buffer[..count]);
        if request.len() > 8192 {
            return error_response(&mut stream, "431 Request Header Fields Too Large", false);
        }
    }

    let first_line = request
        .split(|&byte| byte == b'\n')
        .next()
        .unwrap_or_default();
    let Ok(first_line) = std::str::from_utf8(first_line) else {
        return error_response(&mut stream, "400 Bad Request", false);
    };
    let mut parts = first_line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return error_response(&mut stream, "400 Bad Request", false);
    };
    let head = method == "HEAD";
    if parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return error_response(&mut stream, "400 Bad Request", head);
    }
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
        send_file(&mut file, &mut stream, length)?;
    }
    Ok(())
}

// Linux 的 sendfile 直接在内核内把文件数据交给 socket。
#[cfg(target_os = "linux")]
fn send_file(file: &mut File, stream: &mut TcpStream, mut remaining: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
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
                io::copy(&mut file.take(remaining), stream)?;
                return Ok(());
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

// macOS 等平台使用标准库的流式拷贝。
#[cfg(not(target_os = "linux"))]
fn send_file(file: &mut File, stream: &mut TcpStream, length: u64) -> io::Result<()> {
    io::copy(&mut file.take(length), stream)?;
    Ok(())
}

fn error_response(stream: &mut TcpStream, status: &str, head: bool) -> io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", status.len())?;
    if !head {
        stream.write_all(status.as_bytes())?;
    }
    Ok(())
}
