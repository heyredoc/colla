//! 執行派工用的 CLI 程式：找到它、另外留一份，並封住主程式。

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::config::Config;
use crate::lang::{tl, tlf};
use crate::sys;

/// 已安裝的 CLI。
#[derive(Clone, Debug)]
pub struct Program {
    pub dir: PathBuf,
    pub name: String,
    /// 用來判斷是否換過版本
    pub version: String,
}

impl Program {
    /// 在 PATH 與 `~/.local/bin` 找到目前安裝的版本。
    pub fn installed(cfg: &Config, home: &Path) -> Result<Self> {
        let name = &cfg.agent.program;
        let found = if name.contains('/') {
            Some(sys::expand(name, home))
        } else {
            let path = std::env::var_os("PATH").unwrap_or_default();
            std::env::split_paths(&path).chain([home.join(".local/bin")]).map(|d| d.join(name)).find(|p| p.is_file())
        };
        let real = found
            .and_then(|p| p.canonicalize().ok())
            .with_context(|| tlf!("找不到 {}。請先安裝並登入，或在設定檔的 [agent] program 指定位置", name))?;
        Self::at(&real)
    }

    fn at(file: &Path) -> Result<Self> {
        let meta = fs::metadata(file)?;
        let dir = file.parent().context(tl("程式沒有所在資料夾"))?.to_path_buf();
        let label = dir.file_name().unwrap_or_default().to_string_lossy();
        let version = format!("{label}-{}-{}", meta.size(), meta.mtime());
        let name = file.file_name().unwrap_or_default().to_string_lossy().into();
        Ok(Self { dir, name, version })
    }

    /// 另外複製一份給派工使用。平常用的 CLI 自動更新，不會影響已經測過的這一份。
    ///
    /// `seal` 會讓主程式只能執行、不能讀取。核心對這種程式會禁止其他行程讀取它的記憶體，
    /// 登入後的憑證就只留在它自己手上，不需要管理員調整系統設定。
    pub fn copy_to(&self, to: &Path, seal: bool) -> Result<Self> {
        let _ = fs::remove_dir_all(to);
        if self.dir.file_name().is_some_and(|n| n == "bin") {
            // 和別的程式放在一起時，只拿這一個
            fs::create_dir_all(to)?;
            let dst = to.join(&self.name);
            fs::copy(self.dir.join(&self.name), &dst)?;
            if seal && is_program(&dst).unwrap_or(false) {
                fs::set_permissions(&dst, fs::Permissions::from_mode(0o111))?;
            }
        } else {
            copy_tree(&self.dir, to, seal)?;
        }
        fs::write(to.join(".colla"), format!("{}\n{}", self.name, self.version))?;
        Self::pinned(to).context(tl("複製 CLI 失敗"))
    }

    pub fn pinned(keep: &Path) -> Option<Self> {
        let note = fs::read_to_string(keep.join(".colla")).ok()?;
        let (name, version) = note.split_once('\n')?;
        keep.join(name).is_file().then(|| Self { dir: keep.into(), name: name.into(), version: version.into() })
    }
}

fn copy_tree(from: &Path, to: &Path, seal: bool) -> Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let (e, dst) = {
            let e = e?;
            let d = to.join(e.file_name());
            (e, d)
        };
        let kind = e.file_type()?;
        if kind.is_dir() {
            copy_tree(&e.path(), &dst, seal)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(e.path())?, &dst)?;
        } else {
            fs::copy(e.path(), &dst)?;
            if seal && is_program(&dst).unwrap_or(false) {
                fs::set_permissions(&dst, fs::Permissions::from_mode(0o111))?;
            }
        }
    }
    Ok(())
}

/// 是不是可以直接執行的 ELF 主程式。函式庫必須能讀取才能載入，所以不算。
fn is_program(p: &Path) -> std::io::Result<bool> {
    let mut f = fs::File::open(p)?;
    let mut b = Vec::new();
    f.by_ref().take(4096).read_to_end(&mut b)?;
    if b.len() < 64 || !b.starts_with(b"\x7fELF\x02\x01") {
        return Ok(false);
    }
    let u16_at = |i: usize| b.get(i..i + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]])) as usize;
    let u64_in =
        |b: &[u8], i: usize| b.get(i..i + 8).map_or(0, |x| u64::from_le_bytes(x.try_into().expect("長度固定")));
    if u16_at(16) == 2 {
        return Ok(true);
    }
    let (start, size, count) = (u64_in(&b, 32) as usize, u16_at(54), u16_at(56));
    let part = |kind: u8| (0..count).map(|i| start + i * size).find(|at| b.get(*at..at + 4) == Some(&[kind, 0, 0, 0]));
    // 需要動態載入器（PT_INTERP）的是主程式
    if part(3).is_some() {
        return Ok(true);
    }
    // 靜態連結的主程式不需要載入器，要看動態區段（PT_DYNAMIC）裡有沒有 DF_1_PIE
    let Some(at) = part(2) else { return Ok(false) };
    let mut d = Vec::new();
    f.seek(SeekFrom::Start(u64_in(&b, at + 8)))?;
    f.take(4096).read_to_end(&mut d)?;
    Ok(d.chunks_exact(16).any(|e| u64_in(e, 0) == 0x6fff_fffb && u64_in(e, 8) & 0x0800_0000 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_main_programs_are_sealed() {
        assert!(is_program(Path::new("/bin/sh")).unwrap());
        assert!(is_program(&std::env::current_exe().unwrap()).unwrap());
        assert!(!is_program(Path::new("/etc/passwd")).unwrap());
        let libs = ["/lib/x86_64-linux-gnu/libm.so.6", "/lib64/libm.so.6"];
        if let Some(lib) = libs.iter().map(Path::new).find(|p| p.exists()) {
            assert!(!is_program(lib).unwrap());
        }
        // 靜態連結、位址不固定的主程式：沒有載入器，只有 DF_1_PIE。Grok Build 就是這種
        let elf = |flags: u64| {
            let mut b = vec![0; 64 + 56 + 32];
            b[..6].copy_from_slice(b"\x7fELF\x02\x01");
            (b[16], b[32], b[54], b[56]) = (3, 64, 56, 1);
            (b[64], b[72]) = (2, 120);
            b[120..128].copy_from_slice(&0x6fff_fffb_u64.to_le_bytes());
            b[128..136].copy_from_slice(&flags.to_le_bytes());
            b
        };
        let at = std::env::temp_dir().join(format!("colla-elf-{}", std::process::id()));
        for (flags, main) in [(0x0800_0001, true), (1, false)] {
            fs::write(&at, elf(flags)).unwrap();
            assert_eq!(is_program(&at).unwrap(), main, "{flags:x}");
        }
        fs::remove_file(&at).unwrap();
    }
}
