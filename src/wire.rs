//! Unix socket 上的逐行 JSON，以及用系統回報的 uid 辨識對方。

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::Arc;
use std::time::Duration;

use serde::{de::DeserializeOwned, Serialize};

use crate::lang::{show_line, tr};

/// 單則訊息上限。超過就斷線，避免對方耗盡記憶體。
const MAX_LINE: u64 = 4 << 20;

/// 對方的 uid，由核心提供，無法偽造。
pub fn peer_uid(s: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred 與 len 指向有效且大小正確的記憶體。
    let rc = unsafe {
        libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len)
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(cred.uid)
}

/// 讀下一則訊息。`None` 代表對方正常關閉。
pub fn read<T: DeserializeOwned>(r: &mut impl BufRead) -> io::Result<Option<T>> {
    next_line(r, &mut Vec::new())?.map(|l| parse(&l)).transpose()
}

/// 給畫面和指令列用：文字先換成使用者的語言。
pub fn read_shown<T: DeserializeOwned>(r: &mut impl BufRead) -> io::Result<Option<T>> {
    next_line(r, &mut Vec::new())?.map(|l| parse(&show_line(l))).transpose()
}

fn parse<T: DeserializeOwned>(line: &[u8]) -> io::Result<T> {
    serde_json::from_slice(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// 接續 `line` 裡讀到一半的內容。等太久而中斷時，已經讀到的會留在裡面。
fn next_line(r: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<Option<Vec<u8>>> {
    let most = MAX_LINE.saturating_sub(line.len() as u64);
    let n = r.by_ref().take(most).read_until(b'\n', line)?;
    if n == 0 && line.is_empty() {
        return Ok(None);
    }
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, tr("訊息太長或中斷")));
    }
    Ok(Some(std::mem::take(line)))
}

pub fn line<T: Serialize>(msg: &T) -> Arc<[u8]> {
    let mut v = serde_json::to_vec(msg).expect("訊息都能轉成 JSON");
    v.push(b'\n');
    v.into()
}

/// 傳送端。由專屬的執行緒寫出，不會卡住主迴圈。
/// 對方太慢而塞滿時就斷線，讓它重新連線取得最新狀態。
#[derive(Clone)]
pub struct Out {
    tx: SyncSender<Arc<[u8]>>,
    sock: Arc<UnixStream>,
}

impl Out {
    pub fn new(sock: &UnixStream) -> io::Result<Self> {
        let (tx, rx) = sync_channel::<Arc<[u8]>>(2048);
        let mut w = sock.try_clone()?;
        w.set_write_timeout(Some(Duration::from_secs(20)))?;
        std::thread::spawn(move || {
            while let Ok(buf) = rx.recv() {
                if w.write_all(&buf).is_err() {
                    let _ = w.shutdown(std::net::Shutdown::Both);
                    break;
                }
            }
        });
        Ok(Self { tx, sock: Arc::new(sock.try_clone()?) })
    }

    pub fn send<T: Serialize>(&self, msg: &T) {
        self.send_raw(line(msg));
    }

    pub fn send_raw(&self, buf: Arc<[u8]>) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(buf) {
            self.close();
        }
    }

    pub fn close(&self) {
        let _ = self.sock.shutdown(std::net::Shutdown::Both);
    }
}

/// 指令列用的簡單連線：送一則、收一則。收到的文字已經換成使用者的語言。
pub struct Client {
    r: BufReader<UnixStream>,
    w: UnixStream,
    /// 上次等到一半的訊息
    part: Vec<u8>,
}

impl Client {
    pub fn new(s: UnixStream) -> io::Result<Self> {
        Ok(Self { r: BufReader::new(s.try_clone()?), w: s, part: Vec::new() })
    }

    pub fn send<T: Serialize>(&mut self, msg: &T) -> io::Result<()> {
        self.w.write_all(&line(msg))
    }

    pub fn recv<T: DeserializeOwned>(&mut self, wait: Duration) -> io::Result<Option<T>> {
        self.w.set_read_timeout(Some(wait))?;
        next_line(&mut self.r, &mut self.part)?.map(|l| parse(&show_line(l))).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_is_this_user() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: getuid 沒有前置條件。
        assert_eq!(peer_uid(&a).unwrap(), unsafe { libc::getuid() });
    }

    #[test]
    fn a_message_can_arrive_in_pieces() {
        let (a, mut b) = UnixStream::pair().unwrap();
        let mut c = Client::new(a).unwrap();
        let soon = Duration::from_millis(20);
        b.write_all(b"\"ab").unwrap();
        assert!(c.recv::<String>(soon).is_err());
        b.write_all(b"cd\"\n").unwrap();
        assert_eq!(c.recv::<String>(soon).unwrap(), Some("abcd".into()));
    }

    #[test]
    fn reads_whole_lines_only() {
        let mut r = BufReader::new(&b"\"a\"\n\"b"[..]);
        assert_eq!(read::<String>(&mut r).unwrap(), Some("a".into()));
        assert!(read::<String>(&mut r).is_err());
        assert_eq!(read::<String>(&mut BufReader::new(&b""[..])).unwrap(), None);
    }
}
