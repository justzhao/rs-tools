//! # 08 Linux 容器隔离原型（mini-container）
//!
//! 学习要点
//! - 条件编译：cfg(target_os = "linux") 让内核相关代码只在 Linux 编译。
//! - FFI 与 unsafe：通过 libc 调用 Linux 系统调用，用 CString 和原始指针传递参数。
//! - Namespace：unshare 创建独立 UTS、PID、mount、IPC 空间，新的子进程成为 PID 1。
//! - 挂载隔离：将挂载传播设为 private，并在子进程中重新挂载 procfs。
//! - Cgroup v2：memory.max、pids.max 配置资源限制，写入 cgroup.procs 加入控制组。
//! - 进程与资源管理：Command::pre_exec 在执行用户命令前完成隔离，Drop 尝试清理控制组。
//!
//! 建议阅读顺序：linux::run → Cgroup::create → unshare → pre_exec → Cgroup::drop。
//! tests/demo.rs 中的 demo_container 通过子进程验证，真实隔离需要有相应权限的 Linux。

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("本项目需要 Linux 的 namespace 和 cgroup v2。");
    println!("请在 Linux 虚拟机或支持这些功能的 Linux 主机运行。");
}

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    linux::run()
}

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{CString, OsString};
    use std::fs;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::PathBuf;
    use std::process::Command;
    use std::ptr;

    struct Cgroup {
        path: PathBuf,
    }

    impl Cgroup {
        fn create() -> io::Result<Self> {
            let path = PathBuf::from(format!("/sys/fs/cgroup/mini-rust-{}", std::process::id()));
            fs::create_dir(&path)?;
            let group = Self { path };
            // cgroup v2: 限制进程及所有后代使用的内存和进程数量。
            fs::write(group.path.join("memory.max"), b"67108864")?;
            fs::write(group.path.join("pids.max"), b"32")?;
            Ok(group)
        }
    }

    impl Drop for Cgroup {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir(&self.path) {
                eprintln!("清理 {}: {error}", self.path.display());
            }
        }
    }

    fn check(code: libc::c_int) -> io::Result<()> {
        if code < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn run() -> io::Result<()> {
        let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
        if args.first().is_some_and(|arg| arg == "--") {
            args.remove(0);
        }
        if args.is_empty() {
            args = vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo '子进程:'; hostname; echo PID=$$; for ns in uts pid mnt ipc; do printf '%s: ' \"$ns\"; readlink \"/proc/self/ns/$ns\"; done; cat /proc/self/cgroup; ps -o pid,ppid,comm".into(),
            ];
        }
        if !std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists() {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "需要 cgroup v2"));
        }

        let group = Cgroup::create()?;
        println!("隔离前的 namespace ID:");
        for name in ["uts", "pid", "mnt", "ipc"] {
            let namespace = fs::read_link(format!("/proc/self/ns/{name}"))?;
            println!("  {name}: {}", namespace.display());
        }
        println!(
            "cgroup 限制: memory.max={} bytes, pids.max={}",
            fs::read_to_string(group.path.join("memory.max"))?.trim(),
            fs::read_to_string(group.path.join("pids.max"))?.trim()
        );

        // unshare 创建新的 UTS、mount、IPC namespace。
        // CLONE_NEWPID 会让下一次创建的子进程处于新 PID namespace，成为 PID 1。
        unsafe {
            check(libc::unshare(
                libc::CLONE_NEWUTS | libc::CLONE_NEWNS | libc::CLONE_NEWIPC | libc::CLONE_NEWPID,
            ))?;
            check(libc::sethostname(
                b"mini-rust".as_ptr().cast(),
                b"mini-rust".len(),
            ))?;
            // 防止之后的挂载操作传播回宿主机。
            check(libc::mount(
                ptr::null(),
                b"/\0".as_ptr().cast(),
                ptr::null(),
                libc::MS_REC | libc::MS_PRIVATE,
                ptr::null(),
            ))?;
        }

        let procs = CString::new(group.path.join("cgroup.procs").as_os_str().as_bytes())?;
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);

        // Command 创建子进程后、exec 执行用户命令前，子进程加入 cgroup，
        // 再挂载新 PID namespace 的 procfs。写入 cgroup.procs 的 0 表示当前进程。
        // pre_exec 内只调用系统调用，避免使用需要分配内存的 Rust API。
        unsafe {
            command.pre_exec(move || {
                let fd = libc::open(procs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                check(fd)?;
                let written = libc::write(fd, b"0".as_ptr().cast(), 1);
                let result = if written == 1 {
                    Ok(())
                } else if written < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Err(io::Error::from(io::ErrorKind::WriteZero))
                };
                libc::close(fd);
                result?;

                check(libc::mount(
                    b"proc\0".as_ptr().cast(),
                    b"/proc\0".as_ptr().cast(),
                    b"proc\0".as_ptr().cast(),
                    libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
                    ptr::null(),
                ))?;
                Ok(())
            });
        }
        println!("cgroup: {}", group.path.display());
        let status = command.status()?;
        drop(group);
        if !status.success() {
            std::process::exit(
                status
                    .code()
                    .unwrap_or_else(|| 128 + status.signal().unwrap_or(1)),
            );
        }
        Ok(())
    }
}
