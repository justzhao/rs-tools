use std::process::Command;

// 在子进程中验证容器，避免改变测试进程自己的 namespace。
// Linux 实际隔离需要可写的 cgroup v2 和相应内核权限，因此默认跳过。
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "需要 Linux CAP_SYS_ADMIN 和可写的 cgroup v2"
)]
fn demo_container() {
    let output = Command::new(env!("CARGO_BIN_EXE_mini-container"))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("{stdout}");
    assert!(output.status.success(), "{stderr}");

    #[cfg(target_os = "linux")]
    {
        assert!(stdout.contains("mini-rust"));
        assert!(stdout.contains("PID=1"));
        assert!(stdout.contains("memory.max=67108864"));
    }

    #[cfg(not(target_os = "linux"))]
    assert!(stdout.contains("Linux"));
}
