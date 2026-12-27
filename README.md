# Rust 实战学习项目

8 个独立的 Cargo package，每个 package 各有一个 `src/main.rs`。
根目录为 Cargo workspace，可以在 IDE 中直接打开整个项目。

## 在 IDE 中运行示例测试

打开下面链接中的 Rust 文件，找到对应的 `#[test]` 或 `#[tokio::test]` 函数，点击 IDE 提供的 Run Test 或 Debug Test 即可。测试会自己准备示例数据、启动本地服务、验证结果并退出。

| 项目 | 测试函数 | 观察内容 |
| --- | --- | --- |
| [文本搜索](rust-learning/01-mini-grep/src/main.rs) | `demo_grep` | 字符串切片、匹配中文、正则匹配 |
| [Markdown 死链检查](rust-learning/02-link-checker/src/main.rs) | `demo_link_checker`、`demo_http_link` | DFS、并发检查、HTTP 死链 |
| [目录大小统计](rust-learning/03-dir-size/src/main.rs) | `demo_dir_size` | 串行与并行统计结果 |
| [静态 HTTP 服务器](rust-learning/04-static-http/src/main.rs) | `demo_static_http` | 请求分段、响应头、传输方式 |
| [TTL 缓存](rust-learning/05-ttl-cache/src/main.rs) | `demo_ttl_cache` | 发出 RESP 命令、等待过期 |
| [LSM KV 引擎](rust-learning/06-mini-lsm/src/main.rs) | `demo_lsm` | WAL 重启恢复、归并及删除 |
| [异步反向代理](rust-learning/07-rate-limited-proxy/src/main.rs) | `demo_proxy`、`demo_circuit_breaker` | 连接复用、限流、背压、熔断 |
| [容器隔离原型](rust-learning/08-mini-container/tests/demo.rs) | `demo_container` | Linux 隔离实验，macOS 显示平台提示 |

前 3 个项目也可以直接点击 `main` 运行内置示例，无需配置参数。网络项目可独立运行 `main` 启动服务，示例测试则会自动发送请求。Linux 容器的真实隔离测试需要相应内核权限，默认标记为 ignored。

各项目的具体功能、命令行用法、学习要点与练习见 [完整学习说明](rust-learning/README.md)。
