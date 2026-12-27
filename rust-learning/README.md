# Rust 实战学习项目（8 个）

从基础字符串操作逐步学习并发、网络协议、存储引擎、异步编程和 Linux 系统调用。每个目录都是独立的 Cargo package，只有一个入口 `src/main.rs`，可以分别编译、运行或在 IDE 中启动。没有项目间的代码依赖。也可以在根目录通过 Cargo workspace 使用 `cargo run -p <package>` 单独运行。

建议依次阅读每个 `main.rs`，执行以下示例，然后尝试自己改造。以下每组示例均从 `rust-learning/` 目录开始。

## 无需命令行的学习方式

在支持 Rust 测试的 IDE（例如 RustRover 或启用了 rust-analyzer 的编辑器）打开根目录，找到每个项目源码末尾的 `mod tests`。直接点击测试函数旁的 Run Test / Debug Test，即可在测试输出中查看结果，在核心函数里打断点观察变量。

- 项目 1、2、3 的 `main` 无参数启动时会分别搜索内置文本、检查示例 Markdown、统计自己的源码目录。
- 项目 4、5、7 的测试自动分配本机端口、启动真实服务并发送协议请求，无需自己准备客户端。
- 项目 3、6 的测试会创建临时数据目录，结束后自动清理；项目 6 会模拟关闭并重新打开引擎。
- 项目 8 的可运行测试在 `08-mini-container/tests/demo.rs`。macOS 会验证平台提示；Linux 的真实隔离测试默认跳过，使用具备相应权限的测试运行器执行。

各个示例测试的具体函数名称见根目录 [README](../README.md)。下面保留命令行示例，便于需要时手动进行进一步实验。

## 1. mini-grep — 文本搜索

学习 `BufReader`、字符串切片、迭代器、正则表达式及 `Result`。

```bash
cd 01-mini-grep
cargo run -- 'Rust' example.txt
cargo run -- '切片' example.txt
cargo run -- -i 'rust' example.txt
cargo run -- -E -i 'rust|hello' example.txt
```

逐行搜索一个或多个 UTF-8 文件，输出文件名、行号、匹配内容。默认使用 `find_literal` 手写字符串匹配，`-i` 忽略大小写（普通模式对字符串做小写转换），`-E` 使用正则表达式。

重点阅读 `find_literal`：`char_indices()` 找出 UTF-8 字符的起始字节，`line.get(start..end)` 从原字符串借用 `&str`，比较候选切片与搜索词。匹配成功时返回的 `Option<&str>` 仍借用原字符串。

例如对字符串 `你好Rust`，前两个字符各占 3 个字节，`line.get(6..10)` 得到 `Some("Rust")`，而 `line.get(1..3)` 得到 `None`。

练习：保留空搜索词的特殊处理，把手写循环改写为下面的迭代器链，并解释每一步传递的数据类型。

```rust
line.char_indices()
    .map(|(start, _)| start..start + pattern.len())
    .filter_map(|range| line.get(range))
    .find(|candidate| *candidate == pattern)
```

## 2. link-checker — Markdown 死链检查

学习文件系统 DFS 遍历、Markdown 解析、`Result` 错误传播、线程协调和 HTTP 请求。

```bash
cd 02-link-checker
cargo run -- examples
```

示例包含一个正常链接和一个死链，后者会使程序以状态码 1 退出。支持 Markdown 链接和图片、本地相对路径以及 HTTP(S) URL。纯锚点、其他 scheme 会跳过。远程检查有 8 秒超时，最多 8 个工作线程。

按 `scan_files → visit_path → check_concurrently → check_link` 的顺序阅读。

- 自己使用 `Vec<PathBuf>` 作为栈，调用 `read_dir`、`symlink_metadata` 逐层遍历。
- `thread::scope` 让多个线程借用同一组任务，`AtomicUsize::fetch_add` 分配不同的任务索引，`mpsc` 将每次检查的 `Result` 送回主线程。
- `?` 会提前返回当前失败结果，遍历和链接检查的外层继续处理其他任务。Markdown 语法和实际 HTTP/TLS 实现由对应库处理。

练习：新增嵌套目录和错误链接，把线程数改成 1 和 8，观察结果完成的顺序与耗时。

## 3. dir-size — 多线程目录大小统计

学习 Rayon 的 `par_iter`、`map`、`reduce` 和 Indicatif 进度条。

```bash
cd 03-dir-size
cargo run -- .
# 也可以指定其他目录
cargo run -- ../01-mini-grep
cargo run -- --compare ../01-mini-grep
```

递归统计普通文件的逻辑字节数、文件数量及读取错误，跳过符号链接，进度条用于文件元数据统计。目录遍历与并行统计分为两个阶段。`--compare` 对同一组文件分别执行串行和并行统计，显示两个结果、耗时和比值。

重点阅读 `summarize` 和 `Stats::merge`。串行使用 `iter().map().fold()`，并行使用 `par_iter().map().reduce()`；两者共享相同的数据处理逻辑。目录扫描耗时单独计量，文件系统缓存、磁盘性能和任务规模都会影响耗时。

练习：尝试对较大的目录使用 `RAYON_NUM_THREADS=1` 和 `RAYON_NUM_THREADS=4`，比较执行时间和统计结果。

## 4. static-http — HTTP/1.1 静态文件服务器

学习 `TcpListener`、TCP 字节流、借用解析 HTTP 请求行和 headers、响应头、线程及文件传输。Linux 与 macOS 使用各自的 `sendfile` 系统调用，支持切换到手写用户态缓冲区传输。

```bash
cd 04-static-http
cargo run
```

另开终端测试。

```bash
curl -i http://127.0.0.1:8080/
curl -I http://127.0.0.1:8080/
curl -i http://127.0.0.1:8080/missing.html
printf 'GET / HTTP/1.1\r\nHost: localhost\r\n\r\n' | nc 127.0.0.1 8080
```

默认提供内置示例网页，也可以使用 `cargo run -- ./public 127.0.0.1:9000` 指定根目录和监听地址。支持 GET、HEAD、404 及基本路径校验，每次响应后关闭连接。

另开一个服务对照传输方式。

```bash
cargo run -- --buffered ./public 127.0.0.1:8081
```

重点阅读 `handle`、`parse_request`、`send_buffered` 和 `send_file`。TCP 需要累积字节直至 `\r\n\r\n`；HTTP 字段从接收缓冲区借用；响应头包含 Content-Type、Content-Length 和 Connection。用户态方法通过 read 和 write_all 传输，sendfile 在内核中直接把文件数据送到 socket。日志会显示实际选择的传输方式。

练习：通过 nc 分两次输入同一个 HTTP 请求，观察为什么服务端要反复 read；比较两种传输模式。

## 5. ttl-cache — RESP 内存缓存

学习网络协议解析、二进制数据、`Arc<Mutex<HashMap>>`、过期时间和后台清理。

```bash
cd 05-ttl-cache
cargo run
```

另开终端使用 redis-cli 的 RESP2 模式（默认端口 6380）。

```bash
redis-cli -p 6380 PING
redis-cli -p 6380 SET name Rust
redis-cli -p 6380 GET name
redis-cli -p 6380 SET session hello EX 5
redis-cli -p 6380 TTL session
redis-cli -p 6380 EXPIRE name 20
redis-cli -p 6380 DEL name
```

也可用 `printf 'PING\r\nQUIT\r\n' | nc 127.0.0.1 6380` 进行简单验证。支持 PING、ECHO、SET、GET、DEL、EXPIRE、TTL、QUIT。缓存重启后为空。

用 RESP 原始字节验证刚才存储的键。

```bash
printf '*2\r\n$3\r\nGET\r\n$4\r\nname\r\n*1\r\n$4\r\nQUIT\r\n' | nc 127.0.0.1 6380
```

阅读 `read_command`、`execute`、`Reply::write_to`，分别理解 RESP 数组及长度解析、命令执行、四种响应类型的手写编码。`get_live` 在访问时执行惰性删除，主函数中的后台线程执行主动清理。MutexGuard 在发送响应之前释放。

练习：SET 一个中文值，计算 Bulk String 的 UTF-8 字节长度。设置短 TTL，等待过期后分别尝试 GET 和 TTL，观察 RESP 的空值和整数。

## 6. mini-lsm — 持久化 KV 引擎

学习 WAL、BTreeMap（MemTable）、有序 SSTable、tombstone、flush 和 compaction。

```bash
cd 06-mini-lsm
cargo run -- ./lsm-data
```

在交互终端逐行输入。

```text
set name Rust
set a 1
set b 2
set c 3
status
get name
set name learning
flush
del a
flush
compact
get a
quit
```

重启后继续执行 `get name`，观察持久化结果。达到 4 个不同内存键时自动 flush，达到 3 个 SSTable 时自动 compaction。WAL 和 SSTable 使用 JSON Lines，方便直接观察文件内容。`status` 会显示内存键数、WAL 大小和每个 SSTable 的大小。SSTable 查询为顺序扫描。

重点阅读 `put → flush → write_table → merge_tables`。写操作先写 WAL 再更新 MemTable；flush 将有序内存表写入 SSTable 并清空 WAL；compaction 为每个旧表维护一个游标，每次选最小 key 并保留最新版本，删除标记也参与归并。多路归并在内存中每个表只保留一条当前记录和读缓冲区。

练习：退出后观察 `lsm-data/wal.log` 和 SSTable 内容，重新启动验证恢复；同一个 key 写入不同表后再删除和合并，验证读取结果。

## 7. rate-limited-proxy — 多租户异步 HTTP 反向代理

学习 Tokio 异步任务、手写 HTTP 连接池、每租户固定窗口限流、Semaphore 背压和熔断状态机。

```bash
cd 07-rate-limited-proxy
cargo run
```

默认监听 8082，并自动启动独立演示后端，直接测试。

```bash
curl -i -H 'X-Tenant-ID: alice' http://127.0.0.1:8082/hello
for i in {1..6}; do curl -i -H 'X-Tenant-ID: bob' http://127.0.0.1:8082/; done
curl -i -H 'X-Tenant-ID: other' http://127.0.0.1:8082/
curl -i -H 'X-Tenant-ID: timeout' http://127.0.0.1:8082/slow
```

每个租户每 10 秒最多 5 个请求，全局最多 8 个同时转发请求，等待容量超过 200 毫秒返回 503。上游整个操作的超时为 3 秒，连续 3 次失败时打开熔断器 10 秒。之后进入 HalfOpen，只允许一次试探请求，通过后恢复 Closed。请求和响应体分别限制为 1 MiB 与 4 MiB。

重点阅读 `HttpPool::checkout` 和 `checkin`：用 Tokio TCP 建立连接，让 Hyper 驱动单条 HTTP/1.1 连接；空闲发送端存入 Vec，请求取出连接独占使用，读完响应后再归还。请求失败或连接关闭时丢弃。使用 HTTP 上游时，日志会显示建立、复用、归还连接的过程；HTTPS 上游由 Reqwest 处理 TLS。

观察三个熔断状态及背压。

```bash
# 请在熔断器关闭时执行这组并发请求
for i in {1..9}; do
  curl -s -w ' %{http_code}\n' -H "X-Tenant-ID: load$i" http://127.0.0.1:8082/delay &
done
wait
for i in {1..3}; do curl -i -H 'X-Tenant-ID: failed' http://127.0.0.1:8082/fail; done
curl -i http://127.0.0.1:8082/hello
sleep 10
curl -i http://127.0.0.1:8082/hello
```

使用自定义后端时执行 `cargo run -- 127.0.0.1:8082 http://127.0.0.1:9000`。租户身份在演示中由请求头指定。

练习：调整连接并发数和限流窗口，观察缓存连接数、等待超时与各租户的 429 响应。

## 8. mini-container — Linux 容器隔离原型

学习 Linux 的 `unshare`、UTS/PID/mount/IPC namespaces、procfs 与 cgroup v2。

在 Linux 且具备相应权限、cgroup v2 的 memory 与 pids controller 可用时运行。

```bash
cd 08-mini-container
cargo build
sudo ../../target/debug/mini-container
sudo ../../target/debug/mini-container -- /bin/sh -c 'hostname; echo $$; ps -ef'
```

默认命令会打印隔离前后的 namespace ID、新 hostname、PID 1、独立 procfs，以及 cgroup 路径。父进程还会打印 64 MiB 内存、32 进程的实际限制。当前原型共享宿主文件系统和网络，每次运行后尝试清理自己的 cgroup。它适合在 Linux 虚拟机中学习 namespace 与 cgroup。macOS 编译及执行时会显示平台提示。

重点阅读 `libc::unshare` 的四个标志、`pre_exec` 的时机，以及写入 `cgroup.procs` 时进程如何加入控制组。比较父子进程的 namespace ID，观察 PID 与 hostname 的变化。尝试修改 `memory.max` 和 `pids.max` 的值。
