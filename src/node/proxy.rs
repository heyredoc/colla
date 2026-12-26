//! 沙箱唯一的對外出口：只轉送到允許的主機，而且只能是 HTTPS（CONNECT 443）。
//! 公司內部的模型常常是 http 或別的連接埠，規則裡寫明連接埠（`10.1.2.3:8000`）的才放行。
//!
//! 沙箱本身沒有網路，只掛載了這個 Unix socket。容器內由 `colla box` 把
//! `127.0.0.1:3128` 接到這裡。

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::lang::tl;

pub struct Proxy {
    stop: Arc<AtomicBool>,
    path: std::path::PathBuf,
    denied: Arc<Mutex<BTreeSet<String>>>,
}

#[derive(Clone)]
struct Rules {
    hosts: Arc<Vec<String>>,
    upstream: Option<String>,
    denied: Arc<Mutex<BTreeSet<String>>>,
}

/// 沒寫連接埠的規則只允許 443。
pub fn allowed(host: &str, port: u16, rules: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    rules.iter().any(|r| {
        let (rule, open) = match r.rsplit_once(':').and_then(|(h, p)| Some((h, p.parse().ok()?))) {
            Some((h, p)) => (h, p),
            None => (r.as_str(), 443),
        };
        let same = match rule.strip_prefix("*.") {
            Some(base) => host.strip_suffix(base).is_some_and(|h| h.ends_with('.') && h.len() > 1),
            None => host == rule.to_ascii_lowercase(),
        };
        same && port == open
    })
}

/// 這台主機在 `NO_PROXY` 裡，要直接連。
fn skips_upstream(host: &str, list: &str) -> bool {
    let ip: Option<std::net::Ipv4Addr> = host.parse().ok();
    list.split(',').map(str::trim).filter(|r| !r.is_empty()).any(|r| {
        if let (Some(ip), Some((net, bits))) = (ip, r.split_once('/')) {
            let (Ok(net), Ok(bits)) = (net.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>()) else { return false };
            let mask = u32::MAX.checked_shl(32 - bits.min(32)).unwrap_or(0);
            return u32::from(ip) & mask == u32::from(net) & mask;
        }
        let base = r.trim_start_matches('*').trim_start_matches('.');
        base.is_empty() || host == base || host.strip_suffix(base).is_some_and(|h| h.ends_with('.'))
    })
}

impl Proxy {
    pub fn start(path: &Path, hosts: &[String], upstream: Option<String>) -> io::Result<Self> {
        let l = UnixListener::bind(path)?;
        let (stop, denied) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(BTreeSet::new())));
        let rules = Rules { hosts: Arc::new(hosts.to_vec()), upstream, denied: denied.clone() };
        let done = stop.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                if done.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(s) = s {
                    let rules = rules.clone();
                    std::thread::spawn(move || {
                        let _ = serve(s, &rules);
                    });
                }
            }
        });
        Ok(Self { stop, path: path.into(), denied })
    }

    /// 被擋下的主機，用來提示使用者該不該加進設定。
    pub fn denied(&self) -> Vec<String> {
        self.denied.lock().expect("不會在持有鎖時中斷").iter().cloned().collect()
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // 連一次，讓等待中的 accept 醒來
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn serve(s: UnixStream, rules: &Rules) -> io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut w = s.try_clone()?;
    let mut r = BufReader::new(s.try_clone()?.take(16 * 1024));
    let mut first = String::new();
    r.read_line(&mut first)?;
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? <= 2 {
            break;
        }
        head.push(line);
    }
    let no = |w: &mut UnixStream, what: &str| {
        w.write_all(format!("HTTP/1.1 {what}\r\nContent-Length: 0\r\n\r\n").as_bytes())
    };
    let mut words = first.split_whitespace();
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    // CONNECT 主機:連接埠，或是沒有加密的 GET http://主機:連接埠/路徑
    let plain = target.strip_prefix("http://").map(|t| t.split_at(t.find('/').unwrap_or(t.len())));
    let at = plain.map_or(target, |(at, _)| at);
    let (host, port) = match at.rsplit_once(':').and_then(|(h, p)| Some((h, p.parse::<u16>().ok()?))) {
        Some(x) => x,
        None if plain.is_some() => (at, 80),
        None => return no(&mut w, "403 Forbidden"),
    };
    if (method == "CONNECT") == plain.is_some() {
        return no(&mut w, "403 Forbidden");
    }
    if !allowed(host, port, &rules.hosts) {
        // 擋下不加密的連線是規定，不是少設定了哪個主機
        if plain.is_none() && port == 443 {
            let mut d = rules.denied.lock().expect("不會在持有鎖時中斷");
            if d.len() < 50 {
                d.insert(host.chars().filter(|c| c.is_ascii_graphic()).take(100).collect());
            }
        }
        return no(&mut w, "403 Forbidden");
    }
    let skip = ["NO_PROXY", "no_proxy"].iter().find_map(|k| std::env::var(k).ok()).unwrap_or_default();
    let upstream = rules.upstream.as_deref().filter(|_| plain.is_none() && !skips_upstream(host, &skip));
    let Ok(far) = connect(host, port, upstream) else { return no(&mut w, "502 Bad Gateway") };
    let mut ahead = Vec::new();
    match plain {
        None => w.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?,
        Some((_, path)) => {
            // 一條連線只轉送一次，之後的要求才會重新檢查
            let version = words.next().unwrap_or("HTTP/1.1");
            let mut out = format!("{method} {} {version}\r\n", if path.is_empty() { "/" } else { path });
            let drop = ["proxy-", "connection:", "keep-alive:"];
            for l in head.iter().filter(|l| !drop.iter().any(|d| l.to_ascii_lowercase().starts_with(d))) {
                out += l;
            }
            ahead = format!("{out}Connection: close\r\n\r\n").into_bytes();
        }
    }
    s.set_read_timeout(None)?;
    // 對方可能已經接著送資料，先轉送緩衝區裡剩下的
    ahead.extend(r.buffer());
    (&far).write_all(&ahead)?;
    pipe(s, far)
}

fn connect(host: &str, port: u16, upstream: Option<&str>) -> io::Result<TcpStream> {
    let dial = |target: &str| {
        let mut last = io::Error::new(io::ErrorKind::NotFound, tl("查不到位址"));
        for a in target.to_socket_addrs()? {
            match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    };
    let Some(up) = upstream else { return dial(&format!("{host}:{port}")) };
    let s = dial(up.trim_start_matches("http://").trim_end_matches('/'))?;
    s.set_read_timeout(Some(Duration::from_secs(20)))?;
    (&s).write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n").as_bytes())?;
    // 逐位元組讀到標頭結束，避免多讀到後面的加密內容
    let (mut head, mut b) = (Vec::new(), [0]);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 8192 || (&s).read(&mut b)? == 0 {
            return Err(io::Error::other(tl("代理伺服器沒有正確回應")));
        }
        head.push(b[0]);
    }
    let status = String::from_utf8_lossy(&head);
    if status.split_whitespace().nth(1) != Some("200") {
        return Err(io::Error::other(tl("代理伺服器拒絕連線")));
    }
    s.set_read_timeout(None)?;
    Ok(s)
}

/// 雙向轉送，直到兩邊都結束。
fn pipe(near: UnixStream, far: TcpStream) -> io::Result<()> {
    let (mut near2, mut far2) = (near.try_clone()?, far.try_clone()?);
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut near2, &mut far2);
        let _ = far2.shutdown(Shutdown::Write);
    });
    let (mut near, mut far) = (near, far);
    let _ = io::copy(&mut far, &mut near);
    let _ = near.shutdown(Shutdown::Write);
    let _ = up.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rules() {
        let r = ["*.cursor.sh".to_string(), "cursor.com".into()];
        for ok in ["api2.cursor.sh", "a.b.cursor.sh", "CURSOR.com", "cursor.com."] {
            assert!(allowed(ok, 443, &r), "{ok}");
        }
        for bad in ["cursor.sh", "evilcursor.sh", "x.cursor.com", "cursor.sh.evil.net", ".cursor.sh", ""] {
            assert!(!allowed(bad, 443, &r), "{bad}");
        }
    }

    #[test]
    fn other_ports_must_be_written_out() {
        let r = ["10.1.2.3:8000".to_string(), "*.corp.test:8443".into(), "a.test".into()];
        assert!(allowed("10.1.2.3", 8000, &r) && allowed("llm.corp.test", 8443, &r) && allowed("a.test", 443, &r));
        assert!(!allowed("10.1.2.3", 443, &r) && !allowed("a.test", 80, &r) && !allowed("llm.corp.test", 443, &r));
        let no = "localhost, .corp.test,10.0.0.0/8,*.lab.test";
        for h in ["10.200.0.1", "llm.corp.test", "corp.test", "x.lab.test", "localhost"] {
            assert!(skips_upstream(h, no), "{h}");
        }
        assert!(
            !skips_upstream("11.0.0.1", no) && !skips_upstream("evilcorp.test", no) && !skips_upstream("a.test", "")
        );
        assert!(skips_upstream("anything", "*"));
    }

    #[test]
    fn plain_http_is_passed_on_once_and_without_proxy_headers() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let got = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut b = [0; 2048];
            let n = s.read(&mut b).unwrap();
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi").unwrap();
            String::from_utf8_lossy(&b[..n]).into_owned()
        });
        let p = std::env::temp_dir().join(format!("colla-proxy-{}", crate::sys::hex(&crate::sys::random::<8>())));
        let _proxy = Proxy::start(&p, &[format!("127.0.0.1:{port}")], Some("http://127.0.0.1:1".into())).unwrap();
        let mut s = UnixStream::connect(&p).unwrap();
        let ask = format!("POST http://127.0.0.1:{port}/v1/x HTTP/1.1\r\nHost: h\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\nContent-Length: 4\r\n\r\nbody");
        s.write_all(ask.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(out.ends_with("\r\n\r\nhi"), "{out}");
        assert_eq!(
            got.join().unwrap(),
            "POST /v1/x HTTP/1.1\r\nHost: h\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbody"
        );
    }

    #[test]
    fn refuses_everything_else() {
        let p = std::env::temp_dir().join(format!("colla-proxy-{}", crate::sys::hex(&crate::sys::random::<8>())));
        let proxy = Proxy::start(&p, &["ok.test".into()], None).unwrap();
        let ask = |req: &str| {
            let mut s = UnixStream::connect(&p).unwrap();
            s.write_all(req.as_bytes()).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out.split_whitespace().nth(1).unwrap_or("").to_string()
        };
        assert_eq!(ask("CONNECT evil.test:443 HTTP/1.1\r\n\r\n"), "403");
        assert_eq!(ask("CONNECT ok.test:22 HTTP/1.1\r\n\r\n"), "403", "只允許 443");
        assert_eq!(ask("GET http://ok.test/ HTTP/1.1\r\n\r\n"), "403", "不轉送未加密的內容");
        assert_eq!(ask("CONNECT ok.test:443 HTTP/1.1\r\n\r\n"), "502", "允許但連不上");
        assert_eq!(proxy.denied(), ["evil.test"]);
    }
}
