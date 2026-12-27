# Rust 实战学习项目

8 个独立的 Cargo package，每个 package 各有一个 `src/main.rs`。
根目录为 Cargo workspace，可以在 IDE 中直接打开整个项目。

| 项目 | 根目录启动命令 |
| --- | --- |
| 文本搜索 | `cargo run -p mini-grep -- Rust rust-learning/01-mini-grep/example.txt` |
| Markdown 死链检查 | `cargo run -p link-checker -- rust-learning/02-link-checker/examples` |
| 目录大小统计 | `cargo run -p dir-size -- rust-learning/02-link-checker/examples` |
| 静态 HTTP 服务器 | `cargo run -p static-http` |
| TTL 缓存 | `cargo run -p ttl-cache` |
| LSM KV 引擎 | `cargo run -p mini-lsm` |
| 异步反向代理 | `cargo run -p rate-limited-proxy` |
| 容器隔离原型 | `cargo build -p mini-container && sudo ./target/debug/mini-container`（Linux） |

执行 `cargo build --workspace` 可以编译全部项目。

各项目的具体功能、测试命令、学习要点与练习见 [完整学习说明](rust-learning/README.md)。
