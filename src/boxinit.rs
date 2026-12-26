//! `colla box -- 指令`：在沙箱裡啟動 agent。
//!
//! 沙箱沒有網路介面，這裡把 `127.0.0.1:3128` 接到掛進來的 Unix socket，
//! 再由主機上的 `node::proxy` 決定能不能連出去。

use std::ffi::OsString;
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::process::Command;

use crate::lang::{tl, tlf};

pub const SOCKET: &str = "/run/colla/proxy.sock";
const ADDR: &str = "127.0.0.1:3128";

pub fn run(cmd: &[OsString]) -> i32 {
    let Some((program, args)) = cmd.split_first() else {
        eprintln!("{}", tl("用法：colla box -- 指令"));
        return 2;
    };
    let mut child = Command::new(program);
    child.args(args);
    if std::path::Path::new(SOCKET).exists() {
        match TcpListener::bind(ADDR) {
            Ok(l) => {
                std::thread::spawn(move || {
                    for s in l.incoming().flatten() {
                        std::thread::spawn(move || {
                            let _ = forward(s);
                        });
                    }
                });
                for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
                    child.env(k, format!("http://{ADDR}"));
                }
                child.env("NO_PROXY", "localhost,127.0.0.1").env("NODE_USE_ENV_PROXY", "1");
            }
            Err(e) => eprintln!("{}", tlf!("無法開啟沙箱的出口：{}", e)),
        }
    }
    let child = match child.spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{}", tlf!("無法執行 {}：{}", program.to_string_lossy(), e));
            return 127;
        }
    };
    // 沙箱裡我們是 1 號行程，要負責回收所有結束的子行程
    loop {
        let mut status = 0;
        // SAFETY: status 指向有效的 i32。
        let pid = unsafe { libc::waitpid(-1, &raw mut status, 0) };
        if pid == child.id() as i32 {
            return if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) };
        }
        if pid < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return 1;
        }
    }
}

fn forward(near: TcpStream) -> io::Result<()> {
    let far = UnixStream::connect(SOCKET)?;
    let (mut n2, mut f2) = (near.try_clone()?, far.try_clone()?);
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut n2, &mut f2);
        let _ = f2.shutdown(Shutdown::Write);
    });
    let (mut near, mut far) = (near, far);
    let _ = io::copy(&mut far, &mut near);
    let _ = near.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}
