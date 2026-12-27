# Rust 实战学习项目（8 个）

从基础字符串操作逐步学习并发、网络协议、存储引擎、异步编程和 Linux 系统调用。每个目录都是独立的 Cargo package，只有一个入口 `src/main.rs`，可以分别编译、运行或在 IDE 中启动。没有项目间的代码依赖。也可以在根目录通过 Cargo workspace 使用 `cargo run -p <package>` 单独运行。

建议依次阅读每个 `main.rs`，执行以下示例，然后尝试自己改造。以下每组示例均从 `rust-learning/` 目录开始。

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

练习：支持递归搜索和 `-n` 参数。

## 2. link-checker — Markdown 死链检查

学习目录遍历、Markdown 解析、错误传播、Rayon 并行迭代和 HTTP 请求。

```bash
cd 02-link-checker
cargo run -- examples
```

示例包含一个正常链接和一个死链，后者会使程序以状态码 1 退出。支持 Markdown 链接和图片、本地相对路径以及 HTTP(S) URL。纯锚点、其他 scheme 会跳过。远程检查有 8 秒超时，使用固定 8 个线程。

练习：校验 Markdown 标题锚点、对重复 URL 去重。

## 3. dir-size — 多线程目录大小统计

学习 Rayon 的 `par_iter`、`map`、`reduce` 和 Indicatif 进度条。

```bash
cd 03-dir-size
cargo run -- .
# 也可以指定其他目录
cargo run -- ../01-mini-grep
```

递归统计普通文件的逻辑字节数、文件数量及读取错误，跳过符号链接，进度条用于文件元数据统计。目录遍历与并行统计分为两个阶段。

练习：按一级子目录统计并排序，比较串行和并行耗时。

## 4. static-http — HTTP/1.1 静态文件服务器

学习 `TcpListener`、TCP 字节流、HTTP 请求行、响应头、线程和文件流式传输。Linux 使用 `sendfile`，其他平台使用 `io::copy`。

```bash
cd 04-static-http
cargo run
```

另开终端测试。

```bash
curl -i http://127.0.0.1:8080/
curl -I http://127.0.0.1:8080/
curl -i http://127.0.0.1:8080/missing.html
```

默认提供内置示例网页，也可以使用 `cargo run -- ./public 127.0.0.1:9000` 指定根目录和监听地址。支持 GET、HEAD、404 及基本路径校验，每次响应后关闭连接。

练习：实现 keep-alive 和简单线程池。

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

练习：支持 PX、INCR 和更多 Redis 数据类型。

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

重启后继续执行 `get name`，观察持久化结果。达到 4 个不同内存键时自动 flush，达到 3 个 SSTable 时自动 compaction。WAL 和 SSTable 使用 JSON Lines，方便直接观察文件内容。SSTable 查询为顺序扫描，实际索引和布隆过滤器可作为后续扩展。

练习：增加稀疏索引和层级 compaction。

## 7. rate-limited-proxy — 多租户异步 HTTP 反向代理

学习 Tokio、Axum、Reqwest 连接池、每租户固定窗口限流、Semaphore 背压和简化熔断器。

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

每个租户每 10 秒最多 5 个请求，全局最多 8 个同时转发请求。上游超时为 3 秒，连续 3 次失败时打开熔断器 10 秒。演示后端的 `/fail` 返回 503，连续访问可观察熔断行为。请求和响应体分别限制为 1 MiB 与 4 MiB。

使用自定义后端时执行 `cargo run -- 127.0.0.1:8082 http://127.0.0.1:9000`。租户身份在演示中由请求头指定。

练习：增加 token bucket、可信租户认证和流式转发。

## 8. mini-container — Linux 容器隔离原型

学习 Linux 的 `unshare`、UTS/PID/mount/IPC namespaces、procfs 与 cgroup v2。

在 Linux 且具备相应权限、cgroup v2 的 memory 与 pids controller 可用时运行。

```bash
cd 08-mini-container
cargo build
sudo ../../target/debug/mini-container
sudo ../../target/debug/mini-container -- /bin/sh -c 'hostname; echo $$; ps -ef'
```

可以观察新的 hostname、PID 1、独立 procfs，以及 64 MiB 内存、32 进程的 cgroup 限制。当前原型共享宿主文件系统和网络，每次运行后尝试清理自己的 cgroup。它适合在 Linux 虚拟机中学习 namespace 与 cgroup。macOS 编译及执行时会显示平台提示。

练习：增加 rootfs、网络 namespace 和用户 namespace。
